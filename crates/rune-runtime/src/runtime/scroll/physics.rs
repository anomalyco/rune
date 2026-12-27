//! Runtime state and dispatch helpers for app-level and per-viewport [`crate::ScrollPhysics`].
//!
//! When neither `App::scroll_physics` nor `El::scroll_physics` is configured, every helper here
//! returns `None` or delegates straight to [`StretchCurve`], keeping Rune's built-in scroll,
//! stretch, bounce, and coast paths identical with zero per-node or per-`ScrollState` growth.

use super::*;
use crate::machine::Attempt;
use crate::runtime::scroll_mode::{self as mode, Event as ModeEvent};
use crate::runtime::scroll_touch::{StretchCurve, TouchScroll};
use crate::{HostMomentum, ScrollMotion, ScrollPhysicsBounds, SharedScrollPhysics};

struct ActiveMotion {
    id: NodeId,
    horizontal: bool,
    physics: SharedScrollPhysics,
    motion: ScrollMotion,
    last_offset: f64,
}

/// Runtime-wide custom scroll-physics configuration and the single active `TouchScroll` release
/// motion (if any). Stored once inside [`super::requests::ScrollTables`].
#[derive(Default)]
pub(crate) struct PhysicsState {
    app: Option<SharedScrollPhysics>,
    active: Option<ActiveMotion>,
    /// True only when the app/caller explicitly called `set_trackpad_momentum(false)` (distinct
    /// from the initial `false` default on macOS or headless runtimes).
    trackpad_disabled: bool,
}

impl PhysicsState {
    #[inline]
    pub(crate) fn set_trackpad_disabled(&mut self, disabled: bool) {
        self.trackpad_disabled = disabled;
    }

    #[inline]
    pub(crate) fn trackpad_disabled(&self) -> bool {
        self.trackpad_disabled
    }

    #[inline]
    pub(crate) fn has_active(&self) -> bool {
        self.active.is_some()
    }

    #[inline]
    pub(crate) fn active_key(&self) -> Option<(NodeId, bool)> {
        self.active.as_ref().map(|a| (a.id, a.horizontal))
    }

    #[inline]
    pub(crate) fn clear_for(&mut self, id: NodeId, horizontal: bool) {
        if self.active.as_ref().is_some_and(|a| a.id == id && a.horizontal == horizontal) {
            self.active = None;
        }
    }

    #[inline]
    fn take_for(&mut self, id: NodeId, horizontal: bool) -> Option<ActiveMotion> {
        if self.active.as_ref().is_some_and(|a| a.id == id && a.horizontal == horizontal) {
            self.active.take()
        } else {
            None
        }
    }
}

/// Resolved elastic stretch/unstretch helper for one viewport axis, avoiding borrow conflicts with
/// `self.scroll.scrolls`.
pub(super) struct Stretcher {
    curve: StretchCurve,
    physics: Option<SharedScrollPhysics>,
    view_len: f64,
}

#[inline]
fn clamp_max(max: f64) -> f64 {
    if max.is_finite() && max > 0.0 { max } else { 0.0 }
}

impl Stretcher {
    #[inline]
    pub(super) fn stretch(&self, raw: f64, max: f64) -> f64 {
        let Some(p) = &self.physics else {
            return self.curve.stretch(raw, max);
        };
        let hi = clamp_max(max);
        if !raw.is_finite() {
            return if raw.is_nan() || raw.is_sign_negative() { 0.0 } else { hi };
        }
        let edge = raw.clamp(0.0, hi);
        let pull = raw - edge;
        if pull == 0.0 {
            return raw;
        }
        let over = p.stretch(pull, self.view_len);
        if over.is_finite() { edge + over } else { edge }
    }

    #[inline]
    pub(super) fn inv_stretch(&self, offset: f64, max: f64) -> f64 {
        let Some(p) = &self.physics else {
            return self.curve.inv_stretch(offset, max);
        };
        let hi = clamp_max(max);
        if !offset.is_finite() {
            return if offset.is_nan() || offset.is_sign_negative() { 0.0 } else { hi };
        }
        let edge = offset.clamp(0.0, hi);
        let pulled = offset - edge;
        if pulled == 0.0 {
            return offset;
        }
        let pull = p.unstretch(pulled, self.view_len);
        if pull.is_finite() { edge + pull } else { edge }
    }

    #[inline]
    pub(super) fn host_dead_zone(&self, default: f64) -> f64 {
        let Some(p) = &self.physics else {
            return default;
        };
        let dz = p.host_edge_dead_zone();
        if dz.is_finite() && dz >= 0.0 { dz } else { 0.0 }
    }
}

impl RuntimeCore {
    /// Default [`SharedScrollPhysics`] configured for this runtime, if any.
    #[inline]
    #[doc(hidden)]
    pub fn scroll_physics(&self) -> Option<SharedScrollPhysics> {
        self.scroll.physics.app.clone()
    }

    /// Sets or clears the default [`SharedScrollPhysics`] for this runtime.
    #[inline]
    #[doc(hidden)]
    pub fn set_scroll_physics(&mut self, physics: Option<SharedScrollPhysics>) {
        self.scroll.physics.app = physics;
    }

    /// Applies an optional explicit `trackpad_momentum` setting, or installs a platform default
    /// without marking trackpad physics as explicitly opted out by the app.
    #[inline]
    #[doc(hidden)]
    pub fn apply_trackpad_momentum(&mut self, explicit: Option<bool>, default: bool) {
        match explicit {
            Some(on) => self.set_trackpad_momentum(on),
            None => self.scroll.set_trackpad_momentum(default),
        }
    }

    /// Effective [`SharedScrollPhysics`] for viewport `id`: per-viewport `El::scroll_physics`
    /// overrides app-wide `App::scroll_physics`.
    #[inline]
    pub(super) fn scroll_physics_for(&self, id: NodeId) -> Option<SharedScrollPhysics> {
        self.tree
            .slot_of_id(id)
            .and_then(|i| self.tree.node(i).cold.get())
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_physics.clone())
            .or_else(|| self.scroll.physics.app.clone())
    }

    /// Viewport layout extent along `horizontal` in logical points (`>= 0.0`).
    #[inline]
    pub(super) fn scroll_view_len(&self, id: NodeId, horizontal: bool) -> f64 {
        let Some(i) = self.tree.slot_of_id(id) else {
            return 0.0;
        };
        let r = self.node_target(i);
        let len = if horizontal { r[2] - r[0] } else { r[3] - r[1] };
        if len.is_finite() && len > 0.0 { f64::from(len) } else { 0.0 }
    }

    #[inline]
    pub(super) fn stretcher_for(
        &self,
        id: NodeId,
        horizontal: bool,
        curve: StretchCurve,
    ) -> Stretcher {
        let physics = self.scroll_physics_for(id);
        let view_len = if physics.is_some() { self.scroll_view_len(id, horizontal) } else { 0.0 };
        Stretcher { curve, physics, view_len }
    }

    /// Resolves the [`HostMomentum`] policy for an incoming phased/momentum precise wheel event,
    /// or `None` when the target viewport uses Rune's built-in defaults (or trackpad momentum was
    /// explicitly disabled via `set_trackpad_momentum(false)`).
    pub(crate) fn wheel_physics_mode(
        &self,
        gesture: Attempt,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> Option<HostMomentum> {
        if self.scroll.physics.trackpad_disabled {
            return None;
        }
        let tp = self.scroll.trackpad_state();
        let target = tp
            .panning()
            .map(|(id, _)| id)
            .or_else(|| tp.host_active_id())
            .or_else(|| match self.scroll.wheel_owner_of(gesture) {
                Some(scroll_x::WheelOwner::Horizontal(id)) => Some(*id),
                _ => None,
            })
            .or_else(|| {
                if !x.is_finite() || !y.is_finite() {
                    return None;
                }
                let prefer_x = dx.abs() > dy.abs();
                let primary = if !prefer_x && dy != 0.0 {
                    self.wheel_target(x, y, dy, start)
                        .or_else(|| self.scroll_at_axis_from(x, y, false, start))
                } else {
                    self.scroll_at_axis_from(x, y, prefer_x, start)
                };
                primary.or_else(|| self.scroll_at_axis_from(x, y, !prefer_x, start))
            })
            .or_else(|| self.pointer.touch_scroll().map(TouchScroll::id));
        target
            .and_then(|id| self.scroll_physics_for(id))
            .or_else(|| self.scroll.physics.app.clone())
            .map(|p| p.host_momentum())
    }

    /// Whether an incoming wheel event explicitly marked `momentum = true` should be ignored
    /// before `wheel_began` so it cannot catch or halt a synthesized custom-physics coast.
    #[inline]
    pub(crate) fn ignores_explicit_host_momentum(&self, ev: crate::WheelEvent) -> bool {
        ev.momentum
            && ev.precise
            && !ev.notch
            && self.wheel_physics_mode(
                self.scroll.wheel_gesture(),
                ev.x,
                ev.y,
                ev.dx,
                ev.dy,
                crate::runtime::gesture_dispatch::WheelStart::Unknown,
            ) == Some(HostMomentum::Ignore)
    }

    /// Starts a touch or synthesized-trackpad fling, invoking [`crate::ScrollPhysics::release`]
    /// when custom physics governs `id`.
    pub(super) fn begin_touch_fling(
        &mut self,
        id: NodeId,
        horizontal: bool,
        offset: f64,
        offset_vel: f32,
        max: f64,
    ) {
        self.scroll.physics.clear_for(id, horizontal);
        if let Some(physics) = self.scroll_physics_for(id) {
            let bounds = ScrollPhysicsBounds {
                max: clamp_max(max),
                view_len: self.scroll_view_len(id, horizontal),
                allow_overscroll: self.allows_rubber_band(id, horizontal),
            };
            let mut motion = physics.release(offset, offset_vel, bounds);
            if !motion.offset.is_finite() { motion.offset = offset; }
            if !motion.velocity.is_finite() { motion.velocity = 0.0; }
            let v = motion.velocity;
            self.scroll.physics.active = Some(ActiveMotion {
                id,
                horizontal,
                physics,
                motion,
                last_offset: offset,
            });
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                if horizontal { st.x.set_coast(v); } else { st.mode = st.mode.to_momentum(v); }
            }
            return;
        }
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            if horizontal { st.x.set_coast(offset_vel); } else { st.mode = st.mode.to_momentum(offset_vel); }
        }
    }

    /// Launches a host-trackpad edge rebound via custom [`crate::ScrollPhysics::release`] when
    /// `id` has custom physics configured; returns `true` when handled.
    pub(super) fn try_launch_host_physics_rebound(
        &mut self,
        id: NodeId,
        horizontal: bool,
        offset: f64,
        velocity: f32,
        max: f64,
    ) -> bool {
        let Some(physics) = self.scroll_physics_for(id) else {
            return false;
        };
        if let Some(prev) = self.pointer.touch_scroll()
            && (prev.id() != id || prev.horizontal() != horizontal)
        {
            self.interrupt_scroll_coast(Some((prev.id(), prev.horizontal())));
        }
        let bounds = ScrollPhysicsBounds {
            max: clamp_max(max),
            view_len: self.scroll_view_len(id, horizontal),
            allow_overscroll: self.allows_rubber_band(id, horizontal),
        };
        let mut motion = physics.release(offset, velocity, bounds);
        if !motion.offset.is_finite() { motion.offset = offset; }
        if !motion.velocity.is_finite() { motion.velocity = 0.0; }
        let v0 = motion.velocity;
        self.scroll.physics.active = Some(ActiveMotion {
            id,
            horizontal,
            physics,
            motion,
            last_offset: offset,
        });
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            if horizontal { st.x.set_coast(v0); } else { st.mode = st.mode.to_momentum(v0); }
            st.moved();
        }
        *self.pointer.touch_scroll_mut() = Some(TouchScroll::Coasting {
            id,
            horizontal,
            touch_origin: false,
            curve: StretchCurve::HostTrackpad,
        });
        true
    }

    /// Steps one frame of a custom-physics coast or edge rebound for `(id, horizontal)`.
    /// Returns `None` when no custom physics applies so the caller runs the built-in path.
    pub(super) fn step_custom_physics_coast(
        &mut self,
        id: NodeId,
        horizontal: bool,
        overflow: f64,
        dt: f32,
        allow_rubber: bool,
        instant: bool,
    ) -> Option<bool> {
        let existing = self.scroll.physics.take_for(id, horizontal);
        let physics = match &existing {
            Some(am) => Some(am.physics.clone()),
            None => self.scroll_physics_for(id),
        };
        let physics = physics?;
        let max = clamp_max(overflow);
        let view_len = self.scroll_view_len(id, horizontal);
        let (track_hand, now) = (self.tracks_hand_scroll_hover(), self.clock);
        let (before, v0) = {
            let st = self.scroll.scrolls.get_mut(&id)?;
            if horizontal { st.x.max = max; } else { st.max = max; }
            let raw_v = if horizontal { st.x.coast() } else { st.coast() };
            let v0 = if raw_v.is_finite() { raw_v } else { 0.0 };
            let (offset, _) = st.axis(horizontal);
            if !offset.is_finite() { *offset = 0.0; }
            (*offset, v0)
        };
        let edge = before.clamp(0.0, max);
        let dt_clean = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        let (next, v, done) = if instant {
            (edge, 0.0, true)
        } else {
            let mut am = existing.unwrap_or_else(|| {
                let bounds = ScrollPhysicsBounds { max, view_len, allow_overscroll: allow_rubber };
                let mut motion = physics.release(before, v0, bounds);
                if !motion.offset.is_finite() { motion.offset = before; }
                if !motion.velocity.is_finite() { motion.velocity = 0.0; }
                ActiveMotion { id, horizontal, physics, motion, last_offset: before }
            });
            if (before - am.last_offset).abs() > 1e-9 {
                am.motion.offset += before - am.last_offset;
            }
            am.motion.max = max;
            am.motion.view_len = view_len;
            am.motion.allow_overscroll = allow_rubber;
            let (raw_next, raw_v, mut done) = am.physics.step(&mut am.motion, dt_clean);
            let mut next = if raw_next.is_finite() {
                raw_next
            } else {
                done = true;
                edge
            };
            let mut v = if raw_v.is_finite() { raw_v } else { 0.0 };
            if !allow_rubber && (next < 0.0 || next > max) {
                next = next.clamp(0.0, max);
                v = 0.0;
                done = true;
            }
            if done {
                next = next.clamp(0.0, max);
                v = 0.0;
            } else {
                am.motion.offset = next;
                am.motion.velocity = v;
                am.last_offset = next;
                self.scroll.physics.active = Some(am);
            }
            (next, v, done)
        };
        let moved = (next - before).abs() > 1e-6;
        let moving = !done;
        let source = if before != edge || next < 0.0 || next > max {
            if dt_clean > 0.0 || moved { crate::ScrollSource::EdgeReturn } else { crate::ScrollSource::None }
        } else if moved {
            crate::ScrollSource::Momentum
        } else {
            crate::ScrollSource::None
        };
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            let (offset, _) = st.axis(horizontal);
            *offset = next;
            let was_moving = v0.abs() > 1.0 || before != edge || moving || moved;
            let _ = mode::step(&mut st.mode, ModeEvent::Coast { moving: was_moving, source });
            if horizontal {
                st.x.set_coast(v);
            } else if v != 0.0 {
                st.mode = st.mode.to_momentum(v);
            } else {
                st.halt();
            }
        }
        if moved && track_hand && dt_clean > 0.0 {
            self.note_hand_scroll_frame(id, now);
        }
        Some(moving)
    }
}
