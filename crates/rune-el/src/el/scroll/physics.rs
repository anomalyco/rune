//! Pluggable stretch, release, and per-frame coast/bounce laws ([`ScrollPhysics`]) for touch and
//! phased trackpad scrolling, plus Rune's built-in presets ([`TouchScrollPhysics`],
//! [`TrackpadScrollPhysics`], and [`HostTrackpadScrollPhysics`]).

use std::any::Any;
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use super::super::El;

/// Rubber-band resistance coefficient shared by [`TouchScrollPhysics`] and
/// [`TrackpadScrollPhysics`].
const RUBBER_COEFF: f64 = 0.55;
/// Rubber-band asymptote dimension (logical points).
const RUBBER_DIM: f64 = 300.0;
/// Elastic stretch divisor for [`HostTrackpadScrollPhysics`] (`pull / 20.0`).
const HOST_STRETCH_DIV: f64 = 20.0;
/// Edge pull dead zone (logical points) for [`HostTrackpadScrollPhysics`].
const HOST_DEAD_ZONE: f64 = 10.0;
/// Velocity scale applied when launching a [`HostTrackpadScrollPhysics`] edge bounce.
const HOST_IMPACT_SCALE: f64 = 0.31;
/// Critically damped rebound angular frequency (rad/s) for touch and synthesized trackpad.
const TOUCH_REBOUND_OMEGA: f64 = 14.0;
/// Critically damped rebound angular frequency (rad/s) for host-momentum trackpad.
const HOST_REBOUND_OMEGA: f64 = 12.5;
/// Elastic stretch divisor for [`WebTrackpadScrollPhysics`] (`pull / 32.0`, stiffer than native
/// because inferred browser wheel phases observe finger lift slightly late).
const WEB_STRETCH_DIV: f64 = 32.0;
/// Edge pull dead zone (logical points) for [`WebTrackpadScrollPhysics`].
const WEB_DEAD_ZONE: f64 = 12.0;
/// Velocity scale applied when launching a [`WebTrackpadScrollPhysics`] edge bounce.
const WEB_IMPACT_SCALE: f64 = 0.20;
/// Critically damped rebound angular frequency (rad/s) for [`WebTrackpadScrollPhysics`].
const WEB_REBOUND_OMEGA: f64 = 15.0;
/// Exponential scroll momentum decay rate (iOS normal: `0.998` per ms).
const SCROLL_DECAY: f32 = 2.002;
/// In-bounds coast stop threshold (logical pt/s) for [`TrackpadScrollPhysics`].
const TRACKPAD_END_COAST_VEL: f32 = 1.0;
/// In-bounds coast stop threshold (logical pt/s) for [`TouchScrollPhysics`].
const TOUCH_END_COAST_VEL: f32 = 10.0;
/// Maximum analytic boundary-crossing sub-steps per frame for the exponential presets.
const MAX_BOUNDARY_SPLITS: u8 = 2;

/// Whether a [`ScrollPhysics`] law follows or ignores OS-supplied trackpad momentum events
/// (such as macOS AppKit `momentumPhase` deltas).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HostMomentum {
    /// Ignore OS-supplied momentum deltas and synthesize coasting and edge bounce from
    /// [`ScrollPhysics::release`] and [`ScrollPhysics::step`] when fingers lift.
    #[default]
    Ignore,
    /// Follow OS-supplied momentum deltas 1:1 while in bounds, using [`ScrollPhysics::stretch`]
    /// for elastic overscroll and [`ScrollPhysics::release`] / [`ScrollPhysics::step`] for edge
    /// bounce on lift or momentum impact.
    Follow,
}

/// Viewport bounds supplied to [`ScrollPhysics::release`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollPhysicsBounds {
    /// Maximum in-bounds scroll offset (`>= 0.0`) in logical points.
    pub max: f64,
    /// Viewport extent along the scrolled axis (`>= 0.0`) in logical points.
    pub view_len: f64,
    /// Whether the viewport permits elastic overscroll past `[0.0, max]`
    /// (`false` when [`super::OverscrollBehavior::None`] is set on the axis).
    pub allow_overscroll: bool,
}

/// In-flight release motion returned by [`ScrollPhysics::release`] and advanced each frame by
/// [`ScrollPhysics::step`].
///
/// Rune refreshes [`Self::max`], [`Self::view_len`], and [`Self::allow_overscroll`] before each
/// [`ScrollPhysics::step`] call (and shifts [`Self::offset`] if an anchor shift moved the viewport
/// between frames). Custom laws can store up to four inline scalars in [`Self::data`] with zero
/// allocation, or attach arbitrary typed state via [`Self::with_state`], [`Self::state`], and
/// [`Self::state_mut`].
pub struct ScrollMotion {
    /// Current scroll offset in logical points (`< 0.0` or `> max` when overscrolled).
    pub offset: f64,
    /// Current signed scroll-offset velocity in logical points per second.
    pub velocity: f32,
    /// Current maximum in-bounds scroll offset (`>= 0.0`) in logical points.
    pub max: f64,
    /// Current viewport extent along the scrolled axis (`>= 0.0`) in logical points.
    pub view_len: f64,
    /// Whether the viewport currently permits elastic overscroll past `[0.0, max]`.
    pub allow_overscroll: bool,
    /// Inline scratch scalars for zero-allocation custom laws (for example elapsed time, phase
    /// tag, or initial displacement).
    pub data: [f64; 4],
    state: Option<Box<dyn Any + Send>>,
}

impl fmt::Debug for ScrollMotion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrollMotion")
            .field("offset", &self.offset)
            .field("velocity", &self.velocity)
            .field("max", &self.max)
            .field("view_len", &self.view_len)
            .field("allow_overscroll", &self.allow_overscroll)
            .field("data", &self.data)
            .field("has_state", &self.state.is_some())
            .finish()
    }
}

impl ScrollMotion {
    /// Creates a motion initialized from `offset`, `velocity`, and `bounds`.
    #[inline]
    pub fn new(offset: f64, velocity: f32, bounds: ScrollPhysicsBounds) -> Self {
        Self {
            offset: if offset.is_finite() { offset } else { 0.0 },
            velocity: if velocity.is_finite() { velocity } else { 0.0 },
            max: clean_non_neg(bounds.max),
            view_len: clean_non_neg(bounds.view_len),
            allow_overscroll: bounds.allow_overscroll,
            data: [0.0; 4],
            state: None,
        }
    }

    /// Sets the four inline scratch scalars without allocating.
    #[inline]
    pub fn with_data(mut self, data: [f64; 4]) -> Self {
        self.data = data;
        self
    }

    /// Attaches arbitrary typed state to this motion.
    #[inline]
    pub fn with_state<T: Send + 'static>(mut self, state: T) -> Self {
        self.state = Some(Box::new(state));
        self
    }

    /// Borrows the typed state attached with [`Self::with_state`], if its type matches `T`.
    #[inline]
    pub fn state<T: 'static>(&self) -> Option<&T> {
        self.state.as_deref()?.downcast_ref::<T>()
    }

    /// Mutably borrows the typed state attached with [`Self::with_state`], if its type matches `T`.
    #[inline]
    pub fn state_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.state.as_deref_mut()?.downcast_mut::<T>()
    }
}

/// Custom stretch, release, and per-frame coast/bounce laws for touch and phased trackpad
/// scrolling.
///
/// Install app-wide with `App::scroll_physics` or on a single scroll viewport with
/// [`El::scroll_physics`]. When neither is set, Rune keeps its built-in platform defaults
/// unchanged. Discrete mouse-wheel notch scrolling (`App::wheel_glide`) is unaffected.
pub trait ScrollPhysics: Send + Sync + 'static {
    /// Maps a signed raw pull distance `pull` past a scroll end (logical points; negative past
    /// `0.0`, positive past `max`) to the signed visual overscroll offset past that end, given
    /// the viewport's extent `view_len` along the scrolled axis.
    ///
    /// Implementations should satisfy `stretch(0.0, view_len) == 0.0`, preserve the sign of
    /// `pull`, and be monotonically non-decreasing in `pull`.
    fn stretch(&self, pull: f64, view_len: f64) -> f64;

    /// Inverse of [`Self::stretch`], recovering the signed raw pull distance from a signed visual
    /// overscroll `offset` past an end so catching a rebounding viewport or rebasing after a
    /// bounds change continues with no jump.
    ///
    /// The default implementation inverts monotonic [`Self::stretch`] curves with bounded
    /// bisection. Override it when a closed-form inverse is available.
    fn unstretch(&self, offset: f64, view_len: f64) -> f64 {
        invert_stretch_monotonic(self, offset, view_len)
    }

    /// Starts post-lift (or host-momentum edge-impact) motion from the current scroll `offset`
    /// (logical points) and signed scroll-offset `velocity` (logical points per second) within
    /// `bounds`.
    fn release(&self, offset: f64, velocity: f32, bounds: ScrollPhysicsBounds) -> ScrollMotion;

    /// Advances `motion` by `dt` seconds (`>= 0.0`) and returns `(offset, velocity, done)`.
    ///
    /// Returning `done = true` ends the animation. Rune sanitizes non-finite outputs and clamps
    /// `offset` to `[0.0, motion.max]` when `done` is `true` or when
    /// [`super::OverscrollBehavior::None`] disables overscroll on the axis.
    fn step(&self, motion: &mut ScrollMotion, dt: f32) -> (f64, f32, bool);

    /// Whether to follow or ignore OS-supplied trackpad momentum events (such as macOS AppKit
    /// `momentumPhase`). Defaults to [`HostMomentum::Ignore`] so custom laws own their own
    /// release coast on every platform.
    fn host_momentum(&self) -> HostMomentum {
        HostMomentum::Ignore
    }

    /// Minimum edge pull (logical points) absorbed before entering elastic overscroll when
    /// [`Self::host_momentum`] is [`HostMomentum::Follow`]. Defaults to `0.0`;
    /// [`HostTrackpadScrollPhysics`] returns `10.0` to match AppKit.
    fn host_edge_dead_zone(&self) -> f64 {
        0.0
    }
}

impl<P: ScrollPhysics + ?Sized> ScrollPhysics for Arc<P> {
    #[inline]
    fn stretch(&self, pull: f64, view_len: f64) -> f64 {
        (**self).stretch(pull, view_len)
    }

    #[inline]
    fn unstretch(&self, offset: f64, view_len: f64) -> f64 {
        (**self).unstretch(offset, view_len)
    }

    #[inline]
    fn release(&self, offset: f64, velocity: f32, bounds: ScrollPhysicsBounds) -> ScrollMotion {
        (**self).release(offset, velocity, bounds)
    }

    #[inline]
    fn step(&self, motion: &mut ScrollMotion, dt: f32) -> (f64, f32, bool) {
        (**self).step(motion, dt)
    }

    #[inline]
    fn host_momentum(&self) -> HostMomentum {
        (**self).host_momentum()
    }

    #[inline]
    fn host_edge_dead_zone(&self) -> f64 {
        (**self).host_edge_dead_zone()
    }
}

/// Cheaply cloneable, reference-counted handle to a [`ScrollPhysics`] implementation.
///
/// Store one in app state (or use [`Self::touch`], [`Self::trackpad`], or
/// [`Self::host_trackpad`]) and pass `handle.clone()` to [`El::scroll_physics`] to avoid
/// allocating on each view rebuild and keep memo/paint-keep pointer identity stable.
#[derive(Clone)]
pub struct SharedScrollPhysics(Arc<dyn ScrollPhysics>);

impl SharedScrollPhysics {
    /// Wraps a [`ScrollPhysics`] implementation in a shared handle.
    #[inline]
    pub fn new(physics: impl ScrollPhysics) -> Self {
        Self(Arc::new(physics))
    }

    /// Wraps an existing `Arc<dyn ScrollPhysics>` without an extra allocation.
    #[inline]
    pub fn from_arc(physics: Arc<dyn ScrollPhysics>) -> Self {
        Self(physics)
    }

    /// Shared singleton for [`TouchScrollPhysics`].
    pub fn touch() -> Self {
        static INSTANCE: OnceLock<Arc<dyn ScrollPhysics>> = OnceLock::new();
        Self(Arc::clone(INSTANCE.get_or_init(|| Arc::new(TouchScrollPhysics))))
    }

    /// Shared singleton for [`TrackpadScrollPhysics`].
    pub fn trackpad() -> Self {
        static INSTANCE: OnceLock<Arc<dyn ScrollPhysics>> = OnceLock::new();
        Self(Arc::clone(INSTANCE.get_or_init(|| Arc::new(TrackpadScrollPhysics))))
    }

    /// Shared singleton for [`HostTrackpadScrollPhysics`].
    pub fn host_trackpad() -> Self {
        static INSTANCE: OnceLock<Arc<dyn ScrollPhysics>> = OnceLock::new();
        Self(Arc::clone(INSTANCE.get_or_init(|| Arc::new(HostTrackpadScrollPhysics))))
    }

    /// Shared singleton for [`WebTrackpadScrollPhysics`].
    pub fn web_trackpad() -> Self {
        static INSTANCE: OnceLock<Arc<dyn ScrollPhysics>> = OnceLock::new();
        Self(Arc::clone(INSTANCE.get_or_init(|| Arc::new(WebTrackpadScrollPhysics))))
    }
}

impl<P: ScrollPhysics> From<P> for SharedScrollPhysics {
    #[inline]
    fn from(physics: P) -> Self {
        Self::new(physics)
    }
}

impl Deref for SharedScrollPhysics {
    type Target = dyn ScrollPhysics;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

impl PartialEq for SharedScrollPhysics {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.0), Arc::as_ptr(&other.0))
    }
}

impl Eq for SharedScrollPhysics {}

impl fmt::Debug for SharedScrollPhysics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedScrollPhysics(..)")
    }
}

/// Rune's built-in touchscreen scroll physics preset: asymptotic rubber-band (`0.55`, `300 pt`),
/// exponential deceleration (`2.002 / s`, `0.998` per ms), `10 pt/s` in-bounds stop cutoff, and
/// critically damped edge rebound (`14.0 rad/s`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TouchScrollPhysics;

impl ScrollPhysics for TouchScrollPhysics {
    #[inline]
    fn stretch(&self, pull: f64, _view_len: f64) -> f64 {
        rubber_stretch(pull)
    }

    #[inline]
    fn unstretch(&self, offset: f64, _view_len: f64) -> f64 {
        rubber_unstretch(offset)
    }

    #[inline]
    fn release(&self, offset: f64, velocity: f32, bounds: ScrollPhysicsBounds) -> ScrollMotion {
        ScrollMotion::new(offset, velocity, bounds)
    }

    #[inline]
    fn step(&self, motion: &mut ScrollMotion, dt: f32) -> (f64, f32, bool) {
        step_exponential_elastic(motion, dt, TOUCH_END_COAST_VEL)
    }
}

/// Rune's built-in synthesized trackpad scroll physics preset (used by default on Linux/BSD and
/// iOS): asymptotic rubber-band (`0.55`, `300 pt`), exponential deceleration (`2.002 / s`),
/// `1 pt/s` in-bounds stop cutoff, and critically damped edge rebound (`14.0 rad/s`). Ignores
/// OS-supplied momentum events so Rune synthesizes the coast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TrackpadScrollPhysics;

impl ScrollPhysics for TrackpadScrollPhysics {
    #[inline]
    fn stretch(&self, pull: f64, _view_len: f64) -> f64 {
        rubber_stretch(pull)
    }

    #[inline]
    fn unstretch(&self, offset: f64, _view_len: f64) -> f64 {
        rubber_unstretch(offset)
    }

    #[inline]
    fn release(&self, offset: f64, velocity: f32, bounds: ScrollPhysicsBounds) -> ScrollMotion {
        ScrollMotion::new(offset, velocity, bounds)
    }

    #[inline]
    fn step(&self, motion: &mut ScrollMotion, dt: f32) -> (f64, f32, bool) {
        step_exponential_elastic(motion, dt, TRACKPAD_END_COAST_VEL)
    }
}

/// Rune's built-in macOS AppKit host-momentum trackpad preset: follows OS-supplied momentum
/// deltas 1:1 in bounds, absorbs a `10 pt` edge dead zone, stretches linearly by `pull / 20.0`,
/// and rebounds with `(s0 + 0.31 * v * t) * e^(-12.5 * t)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct HostTrackpadScrollPhysics;

impl ScrollPhysics for HostTrackpadScrollPhysics {
    #[inline]
    fn stretch(&self, pull: f64, _view_len: f64) -> f64 {
        host_stretch(pull, HOST_STRETCH_DIV)
    }

    #[inline]
    fn unstretch(&self, offset: f64, _view_len: f64) -> f64 {
        host_unstretch(offset, HOST_STRETCH_DIV)
    }

    #[inline]
    fn release(&self, offset: f64, velocity: f32, bounds: ScrollPhysicsBounds) -> ScrollMotion {
        host_release(offset, velocity, bounds, HOST_IMPACT_SCALE, HOST_REBOUND_OMEGA)
    }

    #[inline]
    fn step(&self, motion: &mut ScrollMotion, dt: f32) -> (f64, f32, bool) {
        host_step(motion, dt, HOST_REBOUND_OMEGA)
    }

    #[inline]
    fn host_momentum(&self) -> HostMomentum {
        HostMomentum::Follow
    }

    #[inline]
    fn host_edge_dead_zone(&self) -> f64 {
        HOST_DEAD_ZONE
    }
}

/// Stiffer host-momentum trackpad preset for full-page web canvases using inferred wheel phases
/// (`App::web_trackpad_bounce`): follows browser-supplied momentum deltas 1:1 in bounds, absorbs a
/// `12 pt` edge dead zone, stretches linearly by `pull / 32.0`, and rebounds with
/// `(s0 + 0.20 * v * t) * e^(-15.0 * t)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct WebTrackpadScrollPhysics;

impl ScrollPhysics for WebTrackpadScrollPhysics {
    #[inline]
    fn stretch(&self, pull: f64, _view_len: f64) -> f64 {
        host_stretch(pull, WEB_STRETCH_DIV)
    }

    #[inline]
    fn unstretch(&self, offset: f64, _view_len: f64) -> f64 {
        host_unstretch(offset, WEB_STRETCH_DIV)
    }

    #[inline]
    fn release(&self, offset: f64, velocity: f32, bounds: ScrollPhysicsBounds) -> ScrollMotion {
        host_release(offset, velocity, bounds, WEB_IMPACT_SCALE, WEB_REBOUND_OMEGA)
    }

    #[inline]
    fn step(&self, motion: &mut ScrollMotion, dt: f32) -> (f64, f32, bool) {
        host_step(motion, dt, WEB_REBOUND_OMEGA)
    }

    #[inline]
    fn host_momentum(&self) -> HostMomentum {
        HostMomentum::Follow
    }

    #[inline]
    fn host_edge_dead_zone(&self) -> f64 {
        WEB_DEAD_ZONE
    }
}

#[inline]
fn host_stretch(pull: f64, div: f64) -> f64 {
    if !pull.is_finite() {
        return if pull.is_nan() { 0.0 } else if pull.is_sign_positive() { RUBBER_DIM } else { -RUBBER_DIM };
    }
    pull / div
}

#[inline]
fn host_unstretch(offset: f64, div: f64) -> f64 {
    if !offset.is_finite() || offset == 0.0 {
        return 0.0;
    }
    offset * div
}

#[inline]
fn host_release(
    offset: f64,
    velocity: f32,
    bounds: ScrollPhysicsBounds,
    impact_scale: f64,
    omega: f64,
) -> ScrollMotion {
    let max = clean_non_neg(bounds.max);
    let off = if offset.is_finite() { offset } else { 0.0 };
    let vel = if velocity.is_finite() { velocity } else { 0.0 };
    let edge = off.clamp(0.0, max);
    let s0 = off - edge;
    let v0 = if s0 != 0.0 {
        (impact_scale * f64::from(vel) - omega * s0) as f32
    } else if (off == 0.0 && vel < 0.0) || (off == max && vel > 0.0) {
        (impact_scale * f64::from(vel)) as f32
    } else {
        0.0
    };
    ScrollMotion::new(off, v0, bounds)
}

fn host_step(motion: &mut ScrollMotion, dt: f32, omega: f64) -> (f64, f32, bool) {
    let max = clean_non_neg(motion.max);
    let mut offset = if motion.offset.is_finite() { motion.offset } else { 0.0 };
    let mut v = if motion.velocity.is_finite() { motion.velocity } else { 0.0 };
    let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
    let edge = offset.clamp(0.0, max);
    let host_impact = (offset == 0.0 && v < 0.0) || (offset == max && v > 0.0);
    if offset != edge || host_impact {
        if motion.allow_overscroll {
            let prev_disp = offset - edge;
            (offset, v) = rebound_with(offset, v, edge, dt, omega);
            let disp = offset - edge;
            let settled = (prev_disp != 0.0 && prev_disp * disp <= 0.0)
                || (disp.abs() < 0.1
                    && disp * f64::from(v) <= 0.0
                    && !(host_impact && dt == 0.0));
            if settled {
                offset = edge;
                v = 0.0;
            }
        } else {
            offset = edge;
            v = 0.0;
        }
    } else {
        v = 0.0;
    }
    let moving = v.abs() > 1.0 || offset < 0.0 || offset > max || (host_impact && v != 0.0);
    (offset, v, !moving)
}

impl El {
    /// Sets custom touch and phased-trackpad stretch, bounce, and coast laws for this scroll
    /// viewport ([`El::scroll`], [`El::scroll_x`], or [`El::scroll_xy`]), overriding any app-wide
    /// `App::scroll_physics`.
    ///
    /// Accepts any [`ScrollPhysics`] implementation (including [`TouchScrollPhysics`],
    /// [`TrackpadScrollPhysics`], and [`HostTrackpadScrollPhysics`]) or a pre-shared
    /// [`SharedScrollPhysics`] to avoid allocating on each view rebuild.
    ///
    /// When unset, the viewport inherits `App::scroll_physics` or Rune's built-in platform
    /// defaults. Discrete mouse-wheel notch scrolling (`App::wheel_glide`) is unaffected.
    #[inline]
    pub fn scroll_physics(mut self, physics: impl Into<SharedScrollPhysics>) -> Self {
        self.set_scroll_physics_inner(physics.into());
        self
    }

    /// [`El::scroll_physics`] in place.
    #[inline]
    pub fn set_scroll_physics(&mut self, physics: impl Into<SharedScrollPhysics>) -> &mut Self {
        self.set_scroll_physics_inner(physics.into());
        self
    }

    #[inline(never)]
    fn set_scroll_physics_inner(&mut self, physics: SharedScrollPhysics) {
        self.cold_mut().scroll_physics = Some(physics);
    }
}

#[inline]
fn clean_non_neg(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn rubber_stretch(pull: f64) -> f64 {
    if !pull.is_finite() {
        return if pull.is_nan() { 0.0 } else if pull.is_sign_positive() { RUBBER_DIM } else { -RUBBER_DIM };
    }
    pull * RUBBER_COEFF / (1.0 + pull.abs() * RUBBER_COEFF / RUBBER_DIM)
}

#[inline]
fn rubber_unstretch(offset: f64) -> f64 {
    if !offset.is_finite() || offset == 0.0 {
        return 0.0;
    }
    let abs_p = offset.abs().min(RUBBER_DIM * 0.99);
    let over = abs_p / (RUBBER_COEFF * (1.0 - abs_p / RUBBER_DIM));
    offset.signum() * over
}

#[inline]
fn rebound_with(offset: f64, velocity: f32, target: f64, dt: f32, omega: f64) -> (f64, f32) {
    let dt = f64::from(dt);
    let displacement = offset - target;
    let b = f64::from(velocity) + omega * displacement;
    let decay = (-omega * dt).exp();
    (
        target + (displacement + b * dt) * decay,
        ((f64::from(velocity) - omega * b * dt) * decay) as f32,
    )
}

#[inline]
fn is_coast_stopped(v: f32, stop_vel: f32) -> bool {
    if stop_vel > TRACKPAD_END_COAST_VEL {
        v.abs() < stop_vel
    } else {
        v.abs() <= stop_vel
    }
}

fn step_exponential_elastic(motion: &mut ScrollMotion, dt: f32, stop_vel: f32) -> (f64, f32, bool) {
    let max = clean_non_neg(motion.max);
    let before = if motion.offset.is_finite() { motion.offset } else { 0.0 };
    let start_edge = before.clamp(0.0, max);
    let mut v = if motion.velocity.is_finite() { motion.velocity } else { 0.0 };
    let dt64 = if dt.is_finite() && dt > 0.0 { f64::from(dt) } else { 0.0 };
    let allow_rubber = motion.allow_overscroll;

    let mut pos = before;
    if !allow_rubber && before != start_edge {
        pos = start_edge;
        v = 0.0;
    } else if dt64 == 0.0 {
        if before != start_edge {
            if (before - start_edge).abs() < 0.1 && v.abs() < 1.0 {
                pos = start_edge;
                v = 0.0;
            }
        } else {
            let outward = (before == 0.0 && v < 0.0) || (before == max && v > 0.0);
            let halt = if outward { !allow_rubber || v.abs() < 1.0 } else { is_coast_stopped(v, stop_vel) };
            if halt {
                v = 0.0;
            }
        }
    } else {
        let mut rem = dt64;
        let mut splits = 0u8;
        while rem > 0.0 && splits < MAX_BOUNDARY_SPLITS {
            splits += 1;
            let edge = pos.clamp(0.0, max);
            if pos != edge {
                let prev_disp = pos - edge;
                let b = f64::from(v) + TOUCH_REBOUND_OMEGA * prev_disp;
                let (next_pos, next_v) = rebound_with(pos, v, edge, rem as f32, TOUCH_REBOUND_OMEGA);
                let next_disp = next_pos - edge;
                if max > 0.0 && prev_disp * next_disp <= 0.0 && prev_disp * b < 0.0 {
                    let t_cross = (-prev_disp / b).clamp(0.0, rem);
                    pos = edge;
                    v = (b * (-TOUCH_REBOUND_OMEGA * t_cross).exp()) as f32;
                    rem = (rem - t_cross).max(0.0);
                    if rem == 0.0 && is_coast_stopped(v, stop_vel) {
                        v = 0.0;
                    }
                } else {
                    pos = next_pos;
                    v = next_v;
                    if (pos - edge).abs() < 0.1 && v.abs() < 1.0 {
                        pos = edge;
                        v = 0.0;
                    }
                    rem = 0.0;
                }
            } else {
                let decay = (-SCROLL_DECAY * rem as f32).exp();
                let next = pos + f64::from(v * (1.0 - decay) / SCROLL_DECAY);
                let next_v = v * decay;
                let hit = if v < 0.0 && next <= 0.0 {
                    Some(0.0)
                } else if v > 0.0 && next >= max {
                    Some(max)
                } else {
                    None
                };
                if let Some(target) = hit {
                    if !allow_rubber {
                        pos = target;
                        v = 0.0;
                    } else {
                        let dist = target - pos;
                        let v64 = f64::from(v);
                        let (t_hit, v_hit) = if dist == 0.0 || v64 == 0.0 {
                            (0.0, v)
                        } else {
                            let rate = f64::from(SCROLL_DECAY);
                            let ratio = (1.0 - (rate * dist) / v64).clamp(1e-12, 1.0);
                            ((-ratio.ln() / rate).clamp(0.0, rem), (v64 * ratio) as f32)
                        };
                        let post_dt = (rem - t_hit).max(0.0) as f32;
                        if post_dt > 0.0 {
                            (pos, v) = rebound_with(target, v_hit, target, post_dt, TOUCH_REBOUND_OMEGA);
                            if (pos - target).abs() < 0.1 && v.abs() < 1.0 {
                                pos = target;
                                v = 0.0;
                            }
                        } else {
                            pos = target;
                            v = if v_hit.abs() < 1.0 { 0.0 } else { v_hit };
                        }
                    }
                } else {
                    pos = next;
                    v = if is_coast_stopped(next_v, stop_vel) { 0.0 } else { next_v };
                }
                rem = 0.0;
            }
        }
        if !pos.is_finite() {
            pos = start_edge;
        }
        if !v.is_finite() {
            v = 0.0;
        }
    }
    let moving = v.abs() >= 1.0 || pos < 0.0 || pos > max;
    (pos, v, !moving)
}

fn invert_stretch_monotonic<P: ScrollPhysics + ?Sized>(
    physics: &P,
    offset: f64,
    view_len: f64,
) -> f64 {
    if !offset.is_finite() || offset == 0.0 {
        return 0.0;
    }
    let sign = offset.signum();
    let target = offset.abs();
    let eval = |mag: f64| -> f64 {
        let s = physics.stretch(sign * mag, view_len) * sign;
        if s.is_finite() && s > 0.0 { s } else { 0.0 }
    };
    const MAX_PULL: f64 = 1e9;
    let mut lo = 0.0_f64;
    let mut hi = target.max(1.0);
    while eval(hi) < target && hi < MAX_PULL {
        lo = hi;
        hi *= 2.0;
    }
    let at_hi = eval(hi);
    if at_hi <= 0.0 {
        return 0.0;
    }
    if at_hi < target {
        return sign * MAX_PULL;
    }
    for _ in 0..56 {
        let mid = 0.5 * (lo + hi);
        if eval(mid) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    sign * 0.5 * (lo + hi)
}
