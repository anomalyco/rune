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
use super::*;
use crate::machine::Attempt;

pub(in crate::runtime) use super::lock::{WheelLock, WheelOwner};
#[cfg(test)]
use super::lock::{GestureKind, MOMENTUM_GAP, PHASED_IDLE, WHEEL_IDLE, WheelPhase, WheelRun};

/// A wheel event's routed `(dx, dy, unrouted_dy)` in points, positive moving content right and
/// down. With Shift, a delta with no horizontal part turns horizontal (returning the pre-shift
/// vertical delta when non-zero), as browsers and Windows and Linux apps do for a mouse wheel.
/// macOS turns it itself (`shift` is false there), and a delta that already has a horizontal part
/// was turned by the system or comes from a trackpad.
pub(crate) fn wheel_delta_routed(delta: winit::event::MouseScrollDelta, scale: f32, shift: bool, line_points: f32) -> (f32, f32, Option<f32>) {
    let (dx, dy) = match delta {
        winit::event::MouseScrollDelta::PixelDelta(p) => (p.x as f32 / scale, p.y as f32 / scale),
        winit::event::MouseScrollDelta::LineDelta(x, y) => (x * line_points, y * line_points),
    };
    if shift && dx == 0.0 { (dy, 0.0, (dy != 0.0).then_some(dy)) } else { (dx, dy, None) }
}

#[cfg(test)]
pub(crate) fn wheel_delta(delta: winit::event::MouseScrollDelta, scale: f32, shift: bool, line_points: f32) -> (f32, f32) {
    let (dx, dy, _) = wheel_delta_routed(delta, scale, shift, line_points);
    (dx, dy)
}

// Chromium 152: ui/events/event.cc (kWheelDelta on Linux), ui/events/x/events_x_utils.cc
// (XI2 scroll increments), ui/events/cocoa/cocoa_event_utils.h (kScrollbarPixelsPerCocoaTick)
// and cc/input/scroll_utils.h (kPixelsPerLineStep for browser line units).
#[cfg(any(not(target_os = "windows"), test))]
pub(crate) const LINE_POINTS: f32 = if cfg!(target_os = "linux") { 120.0 } else { 40.0 };

#[cfg(any(target_os = "windows", test))]
impl RuntimeCore {
    /// Resolves Windows `LineDelta` points per notch from an `SPI_GETWHEELSCROLLLINES` /
    /// `SPI_GETWHEELSCROLLCHARS` `count`: `(routed_points, vertical_points, page)`.
    pub(crate) fn resolve_windows_wheel_points(&self, delta: winit::event::MouseScrollDelta, count: u32, shift: bool) -> (f32, f32, bool) {
        let winit::event::MouseScrollDelta::LineDelta(x, y) = delta else { return (0.0, 0.0, false) };
        let horizontal = x != 0.0;
        // Chromium 152: ui/events/blink/web_input_event_builders_win.cc, WebMouseWheelEventBuilder.
        const POINTS_PER_SCROLL_LINE: f32 = 100.0 / 3.0;
        if !horizontal && count == u32::MAX {
            // WHEEL_PAGESCROLL: cc/input/input_handler.cc, ResolveScrollGranularityToPixels,
            // uses the smaller of the scroller and the window. Clamp after applying the ticks.
            let page_for = |horiz: bool| {
                const PAGE_FRACTION: f32 = 0.875;
                let viewport = self.pointer().and_then(|(px, py)| self.scroll_at_axis(px, py, horiz))
                    .and_then(|id| self.tree.node_index.get(&id)).map(|&i| self.tree.nodes[i].local);
                let (window, scroller) = if horiz { (self.viewport.0, viewport.map(|r| r.w)) } else { (self.viewport.1, viewport.map(|r| r.h)) };
                let page = scroller.unwrap_or(window).min(window) * self.zoom() * PAGE_FRACTION;
                if y == 0.0 { 0.0 } else { page.max(1.0 / y.abs()) }
            };
            let v_points = page_for(false);
            (if shift { page_for(true) } else { v_points }, v_points, true)
        } else {
            let pts = count as f32 * POINTS_PER_SCROLL_LINE;
            (pts, pts, false)
        }
    }
}

#[cfg(target_os = "windows")]
impl RuntimeCore {
    #[allow(unsafe_code)]
    pub(crate) fn windows_wheel_points(&self, delta: winit::event::MouseScrollDelta, shift: bool) -> (f32, f32, bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES};
        let winit::event::MouseScrollDelta::LineDelta(x, _) = delta else { return (0.0, 0.0, false) };
        let (setting, default) = if x != 0.0 { (SPI_GETWHEELSCROLLCHARS, 1u32) } else { (SPI_GETWHEELSCROLLLINES, 3u32) };
        let mut count = default;
        // SAFETY: both SPI queries write one UINT. Read per event so Settings changes apply immediately.
        if unsafe { SystemParametersInfoW(setting, 0, (&raw mut count).cast(), 0) } == 0 { count = default; }
        self.resolve_windows_wheel_points(delta, count, shift)
    }
}

/// Whether Shift turns the wheel on this platform (macOS does it before the app sees the event).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const SHIFT_TURNS_WHEEL: bool = !cfg!(target_os = "macos");

/// Scroll delta after Chromium's Shift + vertical wheel horizontal turn
/// (`MouseWheelEventQueue::ProcessMouseWheelAck` / `GetPlatformSpecificDefaultEventAction`):
/// turns a purely-vertical Shift wheel (without Ctrl) horizontal when a host has not already
/// swapped `dx`. On macOS, a real Shift + trackpad (`precise == true`) stays vertical while a
/// Shift + mouse wheel (`!precise`) turns horizontal so headless/scripted calls match.
pub(in crate::runtime) fn shift_scroll_delta(ev: crate::WheelEvent) -> (f32, f32) {
    if ev.mods.shift && !ev.mods.ctrl && ev.dx == 0.0 && ev.dy != 0.0 && (SHIFT_TURNS_WHEEL || !ev.precise) {
        (ev.dy, 0.0)
    } else {
        (ev.dx, ev.dy)
    }
}

impl ScrollState {
    /// The offset, velocity and limit on one axis.
    pub(in crate::runtime) fn axis(&mut self, horizontal: bool) -> (&mut f64, f64) {
        if horizontal { (&mut self.x.offset, self.x.max) } else { (&mut self.offset, self.max) }
    }
}

impl requests::ScrollTables {
    /// A delta arrived: a gesture idle too long, or ended and not followed by its momentum,
    /// is over, and this delta starts the next. Without phases, a modifier change or a delta
    /// wholly on the other axis (Shift let go, a tilt, a second wheel) also starts a new gesture.
    #[inline]
    pub(in crate::runtime) fn wheel_delta(&mut self, now: f64, dx: f32, dy: f32, mods: crate::Mods, pending: Option<Attempt>) -> bool {
        self.drop_holds();
        self.wheel_lock.delta(now, dx, dy, mods, pending)
    }

    #[inline]
    pub(super) fn wheel_began_at(&mut self, now: f64, queued: bool, pending: Option<Attempt>) {
        let active = !matches!(self.wheel_lock.owner(), WheelOwner::Unpicked { .. });
        let os_momentum = !self.trackpad_momentum();
        self.wheel_lock.began(now, active, queued, pending, os_momentum);
    }

    #[inline]
    pub(super) fn wheel_ended_at(&mut self, now: f64, cancelled: bool) {
        self.wheel_lock.ended_at(now, cancelled);
    }

    #[inline]
    pub(super) fn wheel_lost(&mut self, pending: Option<Attempt>) {
        self.wheel_lock.lost(pending);
        for st in self.scrolls.values_mut() { st.hand.clear(); }
    }

    /// Steps viewport `id`'s horizontal limit and momentum once `overflow` is known.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_x_state(&mut self, id: NodeId, overflow: f64, dt: f32, catch_up: bool, scale: f64, land_wheel: bool, now: f64, track_hand: bool) -> bool {
        let Some(st) = self.scrolls.get_mut(&id) else { return false };
        st.x.max = overflow.max(0.0);
        let (was_wheel, before) = (matches!(st.x.motion, XMotion::Wheel(_)), st.x.offset);
        let hand = track_hand && (was_wheel || matches!(st.x.motion, XMotion::Momentum(_)) || (matches!(st.x.motion, XMotion::Glide { snap: true, .. }) && st.hand_at(now)));
        let frame = mode::XFrame { spring: st.spring, dt, catch_up, scale, land_wheel };
        let max = st.x.max;
        let stepped = st.x.motion.step(&mut st.x.offset, max, frame);
        if stepped.by_hand { st.moved(); }
        if let Some(source) = stepped.source { st.note_source(source); }
        let moving = stepped.moving;
        let clamped = st.x.offset.clamp(0.0, st.x.max);
        if (clamped - st.x.offset).abs() > 1e-6 {
            st.x.offset = clamped;
            st.note_source(crate::ScrollSource::Programmatic);
        }
        if hand && dt > 0.0 && ((st.x.offset - before).abs() > 1e-6 || (was_wheel && moving)) { st.hand_moved(now); }
        moving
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
        if dx == 0.0 && dy == 0.0 { return; }
        self.wheel_event(crate::WheelEvent::new(dx, dy).at(x, y));
    }

    /// The gesture the oldest wheel delta still waiting for `on_wheel` handlers belongs to: the
    /// only owner a new gesture can hand over to, since the queue runs in order.
    pub(in crate::runtime) fn wheel_pending(&self) -> Option<Attempt> {
        self.frame.queue.iter().find_map(|a| match a {
            Action::Wheel { gesture, .. } => Some(*gesture),
            Action::WheelRepost(r) => Some(r.gesture),
            _ => None,
        })
    }

    /// Whether a wheel delta waits in the queue for `on_wheel` handlers: one of gesture `of`,
    /// or of any gesture.
    pub(in crate::runtime) fn wheel_queued(&self, of: Option<Attempt>) -> bool {
        self.frame.queue.iter().any(|a| match a {
            Action::Wheel { gesture, .. } => of.is_none_or(|of| *gesture == of),
            Action::WheelRepost(r) => of.is_none_or(|of| r.gesture == of),
            _ => false,
        })
    }

    /// Scrolls by a delta no `on_wheel` handler took, on the axis the gesture locked to.
    /// `phased` is that delta's own gesture's policy, which a delta queued before a newer
    /// gesture began keeps.
    pub(in crate::runtime) fn wheel_scroll_for(&mut self, gesture: Attempt, ev: crate::WheelEvent, phased: bool, start: crate::runtime::gesture_dispatch::WheelStart) {
        let (x, y) = (ev.x, ev.y);
        let (dx, dy) = shift_scroll_delta(ev);
        let synth_trackpad = self.scroll.trackpad_momentum() && phased && ev.precise && !ev.notch && !ev.momentum;
        if synth_trackpad {
            if ev.phase == crate::GesturePhase::Began && matches!(self.scroll.trackpad_state(), scroll_trackpad::State::Idle) {
                self.trackpad_began(self.now_clock());
            }
            if dx != 0.0 || dy != 0.0 {
                if self.reduced_motion || self.settled {
                    self.cancel_trackpad_pan_clamped();
                    self.wheel_scroll_axes(gesture, x, y, ev, phased, start);
                } else {
                    self.scroll.wheel_lock.sync_gesture(gesture);
                    if let Some((horizontal, dx, dy)) = self.wheel_scroll_pick(gesture, ev, phased, true, start) {
                        self.trackpad_pan_delta(gesture, x, y, dx, dy, ev.mods, horizontal, start);
                    }
                }
            }
            if ev.phase == crate::GesturePhase::Ended { if ev.cancelled { self.trackpad_lost(); } else { self.trackpad_ended(self.now_clock()); } }
            return;
        }
        if dx == 0.0 && dy == 0.0 { return; }
        self.wheel_scroll_axes(gesture, x, y, ev, phased, start);
    }

    #[allow(clippy::too_many_arguments)]
    fn wheel_scroll_axes(&mut self, gesture: Attempt, x: f32, y: f32, ev: crate::WheelEvent, phased: bool, start: crate::runtime::gesture_dispatch::WheelStart) {
        self.scroll.wheel_lock.sync_gesture(gesture);
        // Without phases, a delta wholly on the other axis is another wheel turning (Shift let
        // go, a tilt, a second device), so it picks afresh rather than being dropped.
        let Some((horizontal, dx, dy)) = self.wheel_scroll_pick(gesture, ev, phased, false, start) else { return };
        if horizontal {
            if dx != 0.0 { self.wheel_x(gesture, x, y, dx, ev.notch, ev.momentum, phased, start); }
        } else if dy != 0.0 {
            if ev.notch {
                self.wheel_notch(x, y, dy, ev.mods, phased, start)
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
    fn wheel_scroll_pick(&mut self, gesture: Attempt, ev: crate::WheelEvent, phased: bool, rubber_band: bool, start: crate::runtime::gesture_dispatch::WheelStart) -> Option<(bool, f32, f32)> {
        let (mut dx, mut dy) = shift_scroll_delta(ev);
        if !phased && let Some((target, mapped_dx)) = self.wheel_x_from_vertical(ev, start) {
            return Some((self.scroll.wheel_lock.repick(gesture, Some(target)), mapped_dx, 0.0));
        }
        if let Some(h) = self.scroll.wheel_lock.keeps_axis(gesture, dx, dy, phased) {
            return Some((h, dx, dy));
        }
        let precise = phased && ev.precise && !ev.notch;
        if precise && let Some(WheelOwner::Unpicked { dx: x, dy: y }) = self.scroll.wheel_lock.owner_of(gesture) {
            dx += x;
            dy += y;
            if (dx == 0.0 && dy == 0.0) || (dx != 0.0 && dy != 0.0 && dx.abs().max(dy.abs()) < 1.0) {
                self.scroll.wheel_lock.set_owner(gesture, WheelOwner::Unpicked { dx, dy });
                return None;
            }
        }
        let across = self.wheel_x_target(ev.x, ev.y, dx, dy, start);
        if precise && dx.abs() > dy.abs() && across.is_none()
            && let Some(edge) = self.scroll_at_axis_from(ev.x, ev.y, true, start)
        {
            if rubber_band && self.scroll_at_axis_from(ev.x, ev.y, false, start).is_none() {
                return Some((self.scroll.wheel_lock.repick(gesture, Some(edge)), dx, dy));
            }
            self.scroll.wheel_lock.set_owner(gesture, WheelOwner::default());
            return None;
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
    pub fn wheel_ended(&mut self) { self.finish_wheel(false); }
    /// The platform cancelled a trackpad gesture (`TouchPhase::Cancelled`): ends without momentum.
    pub(crate) fn wheel_cancelled(&mut self) { self.finish_wheel(true); }
    fn finish_wheel(&mut self, cancelled: bool) {
        let now = self.now_clock();
        self.scroll.wheel_ended_at(now, cancelled);
        if self.paint.has_active_retained_layers() {
            self.finish_retained_pose_wheel_burst();
        }
        self.finish_phased_wheel_snaps();
        if self.scroll.trackpad_momentum() && !self.wheel_queued(None) {
            if cancelled { self.trackpad_lost(); } else { self.trackpad_ended(now); }
        }
    }

    /// The window lost the pointer or focus: a gesture in progress won't report its end here.
    pub(in crate::runtime) fn wheel_lost(&mut self) {
        let pending = self.wheel_pending();
        self.scroll.wheel_lost(pending);
        self.finish_phased_wheel_snaps();
        self.trackpad_lost();
    }

    /// Scrolls the horizontal viewport latched for `gesture` (or the innermost one at (x, y)) by
    /// `dx` points: 1:1, or for whole notches of a wheel eased there as the vertical axis does
    /// (`Self::wheel_notch`).
    #[allow(clippy::too_many_arguments)]
    fn wheel_x(&mut self, gesture: Attempt, x: f32, y: f32, dx: f32, notch: bool, momentum: bool, phased: bool, start: crate::runtime::gesture_dispatch::WheelStart) {
        let latched = match self.scroll.wheel_lock.owner_of(gesture) { Some(WheelOwner::Horizontal(id)) => Some(*id), _ => None }.filter(|id| {
            self.tree.node_index.get(id).is_some_and(|&i| self.is_scroll_viewport(i, true))
        });
        let Some(id) = latched.or_else(|| self.scroll_at_axis_from(x, y, true, start)) else {
            self.wheel_input_begins();
            return;
        };
        self.interrupt_scroll_coast(Some((id, true)));
        let (glides, curve_cfg, scale, now, track_hand) = (notch && self.wheel_glides(), self.scroll.wheel_curve(), f64::from(self.env.scale * self.zoom()), self.now_clock(), self.tracks_hand_scroll_hover());
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { self.wheel_input_begins(); return; };
        let before = st.x.offset;
        if glides {
            let easing = matches!(st.x.motion, XMotion::Wheel(_));
            let mut curve = match st.x.motion { XMotion::Wheel(c) => c, _ => scroll_wheel::WheelEase::still(st.x.offset, curve_cfg) };
            curve.follow(st.x.offset);
            let (base, delta, max) = (curve.target(), st.x.toward(f64::from(dx)), st.x.max);
            let raw_to = (base + delta).clamp(0.0, max);
            let to = self.tree.node_index.get(&id).copied().map_or(raw_to, |vi| self.snap_step_target(vi, true, base, raw_to, max, delta.signum(), delta != 0.0));
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { self.wheel_input_begins(); return; };
            let moved = curve.retarget_with(to, scale, curve_cfg);
            if moved {
                st.x.motion = XMotion::Wheel(curve);
                st.moved();
                if track_hand { st.hand_moved(now); }
            } else if easing {
                st.x.motion = XMotion::Rest;
            }
            self.wheel_input_begins();
            if moved {
                log_event!(self, "wheel-x-notch {dx:.1}");
                self.pointer.scroll_cancels_press(&self.tree, id);
            }
            return;
        }
        let delta = st.x.toward(f64::from(dx));
        st.x.offset = (st.x.offset + delta).clamp(0.0, st.x.max);
        st.x.motion = XMotion::Rest;
        st.moved();
        let moved = st.x.offset != before;
        if moved {
            st.note_source(if momentum { crate::ScrollSource::Momentum } else { crate::ScrollSource::Direct });
            if track_hand { st.hand_moved(now); }
        }
        self.note_wheel_direct_snap(id, true, before, delta, phased);
        self.wheel_input_begins();
        let new_offset = self
            .scroll
            .scrolls
            .get(&id)
            .map_or(rune_motion::Vec2::ZERO, |s| rune_motion::Vec2::new(s.x.offset as f32, s.offset as f32));
        log_event!(self, "wheel-x {dx:.1}");
        if moved {
            self.pointer.scroll_cancels_press(&self.tree, id);
        }
        if self.paint.has_active_retained_layers() {
            let _ = self.route_wheel_to_retained_pose(id, new_offset, rune_motion::Vec2::new(delta as f32, 0.0), moved);
        }
    }

    /// Releases a scroll with velocity (vx, vy) in points per second (positive moves content
    /// right and down), which the runtime decays, on the axis [`Self::wheel_xy`] would pick
    /// for it. [`Self::fling`] is the vertical one.
    pub fn fling_xy(&mut self, x: f32, y: f32, vx: f32, vy: f32) {
        if vx.abs() <= vy.abs() || self.scroll_at_axis(x, y, true).is_none() {
            self.fling(x, y, vy);
            return;
        }
        self.wheel_input_begins();
        let Some(id) = self.scroll_at_axis(x, y, true) else { return };
        if let Some(v) = self.scroll.scrolls.get(&id).map(|st| st.x.toward(f64::from(vx)) as f32) {
            if !self.start_snap_fling(id, true, v) && let Some(st) = self.scroll.scrolls.get_mut(&id) { st.x.motion = XMotion::Momentum(v); }
            let (now, track_hand) = (self.now_clock(), self.tracks_hand_scroll_hover());
            if vx != 0.0 && track_hand && let Some(st) = self.scroll.scrolls.get_mut(&id) { st.hand_moved(now); }
            log_event!(self, "fling-x {vx:.0}");
            if vx != 0.0 { self.pointer.scroll_cancels_press(&self.tree, id); }
        }
    }

    /// How far horizontal viewport `i`'s content reaches past its end edge (its right, or its
    /// left right to left), negative while it fits.
    fn scroll_overflow_x(&self, i: usize) -> f64 {
        let view = self.tree.nodes[i].target;
        let flow = self.tree.nodes[i].flow;
        let s = self.env.scale;
        let mut content_w = self.scroll_children(i)
            .map(|c| {
                let r = self.tree.nodes[c].target;
                f64::from(match flow {
                    crate::el::Flow::Ltr => r[2] - view[0],
                    crate::el::Flow::Rtl => view[2] - r[0],
                })
            })
            .reduce(f64::max)
            .unwrap_or(0.0);
        // Per-line `LineLayout { nowrap: true }` can overflow a fixed-width wrapped text leaf.
        let mut skip_under: Option<usize> = None;
        for j in i + 1..self.tree.nodes.len() {
            let n = &self.tree.nodes[j];
            if n.parent() < Some(i) {
                break;
            }
            if let Some(su) = skip_under {
                if std::iter::successors(n.parent(), |&p| self.tree.nodes[p].parent()).any(|p| p == su) {
                    continue;
                }
                skip_under = None;
            }
            if self.is_exiting(n.id) || !self.scene.contains(n.id) {
                skip_under = Some(j);
                continue;
            }
            if let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout())
                && spec.cold.has_nowrap_line_layout()
            {
                let inner_w = (n.target[2] - n.target[0] - n.inset[0] - n.inset[2]).max(0.0);
                let full_w = laid.view().full_width() / s;
                let caret_pad = if n.input.is_some() { 2.0 } else { 0.0 };
                match flow {
                    crate::el::Flow::Ltr if full_w > inner_w + 0.5 => {
                        let right = n.target[0] + n.inset[0] + full_w.ceil() + n.inset[2].max(caret_pad);
                        content_w = content_w.max(f64::from(right - view[0]));
                    }
                    crate::el::Flow::Rtl => {
                        if let Some((lo, _)) = laid.view().extent() {
                            let lo_pt = lo / s;
                            if lo_pt < -0.5 {
                                let left = n.target[0] + n.inset[0] + lo_pt.floor() - n.inset[0].max(caret_pad);
                                content_w = content_w.max(f64::from(view[2] - left));
                            }
                        }
                    }
                    _ => {}
                }
            }
            if (n.vis.clip.is_some() && n.vis.clip_axes.x()) || (n.scroll.is_some() && n.scroll_axes.x()) {
                skip_under = Some(j);
            }
        }
        content_w - f64::from(view[2] - view[0])
    }

    /// Steps viewport `i`'s horizontal limit and momentum, as `step_scroll` does the vertical.
    pub(in crate::runtime) fn step_scroll_x(&mut self, i: usize, dt: f32, catch_up: bool) -> bool {
        let id = self.tree.nodes[i].id;
        let overflow = self.scroll_overflow_x(i);
        if let Some(active) = self.step_touch_scroll(id, overflow, dt, true) { return active; }
        let scale = f64::from(self.env.scale * self.zoom());
        let land_wheel = !self.wheel_glides();
        let track_hand = self.tracks_hand_scroll_hover();
        self.scroll.step_x_state(id, overflow, dt, catch_up, scale, land_wheel, self.clock, track_hand)
    }

    /// `Tx::scroll_into_view` on x: scrolls the nearest horizontal viewport around row `key`
    /// (within `scope`, when given) just far enough to show it, leaving its `El::scroll_margin`.
    pub(in crate::runtime) fn reveal_row_x(&mut self, app: &mut dyn AppDriver, scope: Option<&str>, key: &str, highlight: Option<&str>, instant: bool) {
        for pass in 0..4 {
            let mut estimated = false;
            let geometry = self.resolve_reveal_target(scope, key, highlight)
                .map(|(i, [x0, _, x1, _], _)| (i, x0, (x1 - x0).max(0.0)))
                .and_then(|(i, target_x, target_w)| {
                    let v = std::iter::successors(self.tree.nodes[i].parent(), |&p| self.tree.nodes[p].parent())
                        .take_while(|&p| in_scope(&self.tree.nodes[p].path, scope))
                        .find(|&p| self.tree.nodes[p].scroll.is_some() && self.tree.nodes[p].scroll_axes.x())?;
                    let view = &self.tree.nodes[v];
                    let start = match view.flow {
                        crate::el::Flow::Ltr => target_x - view.target[0],
                        crate::el::Flow::Rtl => view.target[2] - (target_x + target_w),
                    };
                    Some((v, f64::from(start), f64::from(target_w), f64::from(view.local.w)))
                })
                .or_else(|| {
                    let (list, index) = self.resolve_virtual_row(scope, key)?;
                    if !list.horizontal { return None; }
                    let id = *self.tree.path_ids.get(list.scroll_path.as_str())?;
                    let v = *self.tree.node_index.get(&id)?;
                    estimated = true;
                    let left = f64::from(list.top) + f64::from(list.pad_left) + list.item_offset(index);
                    let width = f64::from(list.item_extent(index));
                    Some((v, left, width, f64::from(list.viewport)))
                });
            let Some((v, left, width, viewport)) = geometry else { return };
            if self.tree.nodes[v].hidden { return; }
            let (margin, id) = (f64::from(self.tree.nodes[v].scroll_edges.margin), self.tree.nodes[v].id);
            let max = self.scroll_overflow_x(v).max(0.0);
            let cur = {
                let Some(st) = self.scroll.scrolls.get_mut(&id) else { return };
                st.x.max = max;
                st.x.offset
            };
            let raw_offset = scroll_edge::reveal(cur, left, width, viewport, margin).clamp(0.0, max);
            let offset = if estimated {
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.snap.clear_axis(true);
                }
                raw_offset
            } else if pass > 0 || (raw_offset - cur).abs() > 1e-6 {
                let eff_margin = margin.min(((viewport - width) / 2.0).max(0.0));
                let vis_lo = left + width + eff_margin - viewport;
                let vis_hi = left - eff_margin;
                self.snap_reveal_target(v, true, raw_offset, (vis_lo, vis_hi), max)
            } else {
                cur
            };
            if (offset - cur).abs() < 1e-6 && pass > 0 { return; }
            if let Some(st) = self.scroll.scrolls.get_mut(&id) && offset != st.x.offset {
                st.x.offset = offset;
                st.x.motion = XMotion::Rest;
                st.moved();
                st.note_source(crate::ScrollSource::Programmatic);
            }
            let window = if pass == 0 { self.virtual_window_changed() } else { self.virtual_viewport_uncovered() };
            if !window { return; }
            self.commit_virtual_scroll(app, &Tx { commit: if instant { Commit::Instant } else { Commit::Animate }, ..Tx::default() });
        }
    }
}

#[cfg(test)]
#[path = "x_tests.rs"]
mod tests;
