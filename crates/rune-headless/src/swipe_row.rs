//! Headless row swipe-actions state machine and key helpers.
//!
//! Coordinates swipe-to-reveal action trays across a list (including `El::virtual_rows`) with at
//! most one open row at a time, partial-reveal threshold and velocity flick snapping, full-swipe
//! first-action commit with a hysteresis-guarded haptic latch, and an open context-menu anchor for
//! pointer and keyboard invocation.
//!
//! Stepped deterministically via [`SwipeState::step`] with zero wall-clock calls (`Tx::clock`
//! seconds are supplied by the caller) and zero visual chrome or design tokens.

use rune::machine::Effects;

#[cfg(test)]
#[path = "swipe_row_tests.rs"]
mod tests;

/// Default width (logical points) of each revealed swipe action button.
pub const DEFAULT_ACTION_WIDTH: f32 = 76.0;
/// Default fraction (`0.0..=1.0`) of total tray width required to snap open on a slow release.
pub const DEFAULT_REVEAL_THRESHOLD: f32 = 0.45;
/// Default fraction (`0.0..=1.0`) of row width required to arm/commit full-swipe on the first action.
pub const DEFAULT_FULL_SWIPE_FRACTION: f32 = 0.62;
/// Default hysteresis band (fraction of row width) below full-swipe threshold to disarm the latch.
pub const DEFAULT_FULL_SWIPE_HYSTERESIS: f32 = 0.06;
/// Default horizontal release velocity (points/second) for a fast flick open or closed.
pub const DEFAULT_SWIPE_VELOCITY: f32 = 300.0;
/// Default rubber-band overswipe limit (logical points) when full-swipe is disabled.
pub const DEFAULT_OVERSWIPE_LIMIT: f32 = 48.0;

const MIN_VELOCITY_DT: f64 = 1e-4;
const STALE_VELOCITY_DT: f64 = 0.12;
const FLICK_COMMIT_STALE_VELOCITY_DT: f64 = 0.08;
const VELOCITY_EMA_ALPHA: f32 = 0.65;
const FULL_SWIPE_TRAY_CLEARANCE: f32 = 24.0;
const MAX_FULL_SWIPE_FRACTION: f32 = 0.90;

fn finite_nonneg(v: f32, fallback: f32) -> f32 { if v.is_finite() { v.max(0.0) } else { fallback } }
fn finite_pos(v: f32) -> Option<f32> { (v.is_finite() && v > 0.0).then_some(v) }
fn finite_clamp(v: f32, lo: f32, hi: f32, fb: f32) -> f32 { if v.is_finite() { v.clamp(lo, hi) } else { fb } }
fn finite_time(now: f64) -> f64 { if now.is_finite() { now } else { 0.0 } }
fn finite_delta(v: f32) -> f32 { if v.is_finite() { v } else { 0.0 } }

fn rubber_band(excess: f32, limit: f32) -> f32 {
    if !excess.is_finite() || excess <= 0.0 || limit <= 0.0 { 0.0 } else { (excess * limit) / (excess + limit) }
}

/// Standard swipe row sliding foreground content key: `{key}-content`.
pub fn swipe_content_key(key: &str) -> String { [key, "-content"].concat() }
/// Standard revealed swipe action button key: `{row_key}-action-{action_id}`.
pub fn swipe_action_key(row_key: &str, action_id: &str) -> String { [row_key, "-action-", action_id].concat() }
/// Standard companion context-menu overlay key: `{key}-context-menu`.
pub fn swipe_menu_key(key: &str) -> String { [key, "-context-menu"].concat() }

/// Which edge of a row hosts a revealed swipe action tray.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SwipeSide {
    /// Leading edge (left in LTR, right in RTL), revealed by positive logical offset.
    Leading,
    /// Trailing edge (right in LTR, left in RTL), revealed by negative logical offset.
    Trailing,
}

/// Thresholds and defaults for [`SwipeState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwipeConfig {
    pub action_width: f32,
    pub reveal_threshold: f32,
    pub full_swipe_fraction: f32,
    pub full_swipe_hysteresis: f32,
    pub flick_velocity: f32,
    pub leading_full_swipe: bool,
    pub trailing_full_swipe: bool,
    pub overswipe_limit: f32,
}

impl Default for SwipeConfig {
    fn default() -> Self {
        Self {
            action_width: DEFAULT_ACTION_WIDTH,
            reveal_threshold: DEFAULT_REVEAL_THRESHOLD,
            full_swipe_fraction: DEFAULT_FULL_SWIPE_FRACTION,
            full_swipe_hysteresis: DEFAULT_FULL_SWIPE_HYSTERESIS,
            flick_velocity: DEFAULT_SWIPE_VELOCITY,
            leading_full_swipe: true,
            trailing_full_swipe: true,
            overswipe_limit: DEFAULT_OVERSWIPE_LIMIT,
        }
    }
}

impl SwipeConfig {
    pub fn action_width(mut self, width: f32) -> Self {
        self.action_width = finite_nonneg(width, DEFAULT_ACTION_WIDTH).max(1.0);
        self
    }
    pub fn reveal_threshold(mut self, fraction: f32) -> Self {
        self.reveal_threshold = finite_clamp(fraction, 0.05, 0.95, DEFAULT_REVEAL_THRESHOLD);
        self
    }
    pub fn full_swipe_fraction(mut self, fraction: f32) -> Self {
        self.full_swipe_fraction =
            finite_clamp(fraction, 0.25, MAX_FULL_SWIPE_FRACTION, DEFAULT_FULL_SWIPE_FRACTION);
        self
    }
    pub fn full_swipe_hysteresis(mut self, fraction: f32) -> Self {
        self.full_swipe_hysteresis = finite_clamp(fraction, 0.0, 0.25, DEFAULT_FULL_SWIPE_HYSTERESIS);
        self
    }
    pub fn flick_velocity(mut self, velocity: f32) -> Self {
        self.flick_velocity = finite_nonneg(velocity, DEFAULT_SWIPE_VELOCITY);
        self
    }
    pub fn leading_full_swipe(mut self, enabled: bool) -> Self { self.leading_full_swipe = enabled; self }
    pub fn trailing_full_swipe(mut self, enabled: bool) -> Self { self.trailing_full_swipe = enabled; self }
    pub fn overswipe_limit(mut self, points: f32) -> Self {
        self.overswipe_limit = finite_nonneg(points, DEFAULT_OVERSWIPE_LIMIT);
        self
    }
}

/// Per-row width and enabled action tray geometry supplied during a swipe gesture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwipeRowBounds {
    pub row_width: f32,
    pub leading_width: f32,
    pub trailing_width: f32,
    pub leading_full_swipe: bool,
    pub trailing_full_swipe: bool,
}

impl SwipeRowBounds {
    /// Builds sanitized bounds from `row_width`, action counts, and `config`.
    pub fn new(row_width: f32, leading_count: usize, trailing_count: usize, config: &SwipeConfig) -> Self {
        let w = finite_nonneg(row_width, 0.0);
        Self {
            row_width: w,
            leading_width: (leading_count as f32 * config.action_width).min(w),
            trailing_width: (trailing_count as f32 * config.action_width).min(w),
            leading_full_swipe: config.leading_full_swipe && leading_count > 0 && w > 0.0,
            trailing_full_swipe: config.trailing_full_swipe && trailing_count > 0 && w > 0.0,
        }
    }
    pub fn tray_width(&self, side: SwipeSide) -> f32 {
        match side {
            SwipeSide::Leading => finite_nonneg(self.leading_width, 0.0),
            SwipeSide::Trailing => finite_nonneg(self.trailing_width, 0.0),
        }
    }
    pub fn allows_full_swipe(&self, side: SwipeSide) -> bool {
        let w = finite_nonneg(self.row_width, 0.0);
        match side {
            SwipeSide::Leading => self.leading_full_swipe && self.leading_width > 0.0 && w > 0.0,
            SwipeSide::Trailing => self.trailing_full_swipe && self.trailing_width > 0.0 && w > 0.0,
        }
    }
    /// Positive swipe magnitude where full-swipe arms on `side`.
    pub fn full_swipe_distance(&self, config: &SwipeConfig, side: SwipeSide) -> f32 {
        let w = finite_nonneg(self.row_width, 0.0);
        if w <= 0.0 { return f32::INFINITY; }
        let cap = w * MAX_FULL_SWIPE_FRACTION;
        let min_past_tray = (self.tray_width(side) + FULL_SWIPE_TRAY_CLEARANCE).min(cap);
        (w * config.full_swipe_fraction).max(min_past_tray).min(cap)
    }
    /// Positive swipe magnitude below which an armed full-swipe disarms (with hysteresis).
    pub fn full_swipe_disarm_distance(&self, config: &SwipeConfig, side: SwipeSide) -> f32 {
        let w = finite_nonneg(self.row_width, 0.0);
        let arm = self.full_swipe_distance(config, side);
        (arm - w * config.full_swipe_hysteresis).max(self.tray_width(side).min(arm))
    }
}

/// Active swipe phase across a list of rows keyed by `Id`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum SwipePhase<Id> {
    #[default]
    Closed,
    Dragging {
        id: Id,
        offset: f32,
        start_offset: f32,
        start_side: Option<SwipeSide>,
        velocity: f32,
        full_swipe_armed: Option<SwipeSide>,
    },
    Open { id: Id, side: SwipeSide, offset: f32 },
}

/// Open context-menu anchor stored inside [`SwipeState`].
#[derive(Clone, Debug, PartialEq)]
pub struct SwipeContextMenu<Id> {
    pub id: Id,
    pub point: [f32; 2],
}

/// Events fed into [`SwipeState::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum SwipeEvent<Id> {
    DragStart { id: Id, bounds: SwipeRowBounds, now: f64 },
    DragMove { id: Id, logical_dx: f32, bounds: SwipeRowBounds, now: f64 },
    DragEnd { id: Id, logical_dx: f32, bounds: SwipeRowBounds, now: f64 },
    DragCancel { id: Id },
    Open { id: Id, side: SwipeSide, width: f32 },
    Close,
    CloseRow(Id),
    OpenContextMenu { id: Id, point: [f32; 2] },
    CloseContextMenu,
}

/// Side effects emitted by [`SwipeState::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwipeEffect<Id> {
    Opened { id: Id, side: SwipeSide },
    Closed(Id),
    FullSwipeArmed { id: Id, side: SwipeSide },
    FullSwipeDisarmed { id: Id, side: SwipeSide },
    Committed { id: Id, side: SwipeSide },
    ContextMenuOpened(Id),
    ContextMenuClosed(Id),
}

/// App-owned list-level swipe state machine: single open row, drag offset, commit-haptic latch,
/// and open context-menu anchor.
#[derive(Clone, Debug, PartialEq)]
pub struct SwipeState<Id> {
    config: SwipeConfig,
    phase: SwipePhase<Id>,
    menu: Option<SwipeContextMenu<Id>>,
    reduced_motion: bool,
    last_dx: f32,
    last_time: f64,
    last_move_time: f64,
    has_velocity: bool,
    flick_commit_velocity: f32,
    has_flick_velocity: bool,
    full_swipe_distance: Option<f32>,
    full_swipe_flick_velocity: Option<f32>,
    full_swipe_flick_min_distance: f32,
}

impl<Id> Default for SwipeState<Id> {
    fn default() -> Self { Self::new() }
}

impl<Id> SwipeState<Id> {
    pub fn new() -> Self { Self::with_config(SwipeConfig::default()) }
    pub fn with_config(config: SwipeConfig) -> Self {
        Self {
            config,
            phase: SwipePhase::Closed,
            menu: None,
            reduced_motion: false,
            last_dx: 0.0,
            last_time: 0.0,
            last_move_time: 0.0,
            has_velocity: false,
            flick_commit_velocity: 0.0,
            has_flick_velocity: false,
            full_swipe_distance: None,
            full_swipe_flick_velocity: None,
            full_swipe_flick_min_distance: 0.0,
        }
    }
    pub fn config(&self) -> &SwipeConfig { &self.config }
    pub fn set_config(&mut self, config: SwipeConfig) { self.config = config; }
    pub fn config_mut(&mut self) -> &mut SwipeConfig { &mut self.config }
    pub fn phase(&self) -> &SwipePhase<Id> { &self.phase }
    pub fn open_row(&self) -> Option<(&Id, SwipeSide)> {
        match &self.phase {
            SwipePhase::Open { id, side, .. } => Some((id, *side)),
            _ => None,
        }
    }
    pub fn context_menu(&self) -> Option<&SwipeContextMenu<Id>> { self.menu.as_ref() }
    pub fn reduced_motion(&self) -> bool { self.reduced_motion }
    pub fn set_reduced_motion(&mut self, reduced: bool) { self.reduced_motion = reduced; }
    /// Explicit full-swipe commit distance in logical points, or `None` when using
    /// [`SwipeConfig::full_swipe_fraction`] and the tray clearance floor.
    pub fn full_swipe_distance(&self) -> Option<f32> {
        self.full_swipe_distance
    }
    /// Sets an explicit full-swipe commit distance in logical points, replacing
    /// [`SwipeConfig::full_swipe_fraction`] and the tray clearance floor (clamped to the row
    /// width). `None`, non-finite, or `<= 0.0` restores the default fraction and tray floor.
    ///
    /// Stored on [`SwipeState`] rather than [`SwipeConfig`] so `SwipeConfig` keeps its existing
    /// public struct-literal shape without breaking callers.
    pub fn set_full_swipe_distance(&mut self, points: Option<f32>) {
        self.full_swipe_distance = points.and_then(finite_pos);
    }
    /// Builder form of [`Self::set_full_swipe_distance`].
    #[must_use]
    pub fn with_full_swipe_distance(mut self, points: f32) -> Self {
        self.set_full_swipe_distance(Some(points));
        self
    }
    /// Effective positive swipe magnitude where full-swipe arms on `side` for `bounds`.
    pub fn full_swipe_distance_for(&self, bounds: SwipeRowBounds, side: SwipeSide) -> f32 {
        let Some(dist) = self.full_swipe_distance else {
            return bounds.full_swipe_distance(&self.config, side);
        };
        let w = finite_nonneg(bounds.row_width, 0.0);
        if w <= 0.0 { f32::INFINITY } else { dist.min(w) }
    }
    /// Effective positive swipe magnitude below which an armed full-swipe disarms on `side`.
    pub fn full_swipe_disarm_distance_for(&self, bounds: SwipeRowBounds, side: SwipeSide) -> f32 {
        if self.full_swipe_distance.is_none() {
            return bounds.full_swipe_disarm_distance(&self.config, side);
        }
        let arm = self.full_swipe_distance_for(bounds, side);
        if !arm.is_finite() {
            return f32::INFINITY;
        }
        let hyst = finite_clamp(
            self.config.full_swipe_hysteresis,
            0.0,
            0.25,
            DEFAULT_FULL_SWIPE_HYSTERESIS,
        );
        (arm * (1.0 - hyst)).max(0.0)
    }
    /// Release velocity threshold (points/second) for flick-to-commit, or `None` when disabled.
    pub fn full_swipe_flick_velocity(&self) -> Option<f32> {
        self.full_swipe_flick_velocity
    }
    /// Minimum travel (logical points) toward the committed side required for flick-to-commit.
    pub fn full_swipe_flick_min_distance(&self) -> f32 {
        self.full_swipe_flick_min_distance
    }
    /// Enables flick-to-commit on release when signed velocity is at least `velocity` (pt/s) and
    /// travel toward the side is at least `min_distance` (logical points), emitting
    /// [`SwipeEffect::FullSwipeArmed`] (haptic) followed by [`SwipeEffect::Committed`] when the
    /// side allows full swipe. Passing `None`, a non-finite or `<= 0.0` velocity, or a non-finite
    /// `min_distance` disables flick-to-commit; negative `min_distance` clamps to `0.0`. Checked
    /// before [`SwipeConfig::flick_velocity`] tray snapping.
    pub fn set_full_swipe_flick(&mut self, velocity: Option<f32>, min_distance: f32) {
        match velocity.and_then(finite_pos) {
            Some(v) if min_distance.is_finite() => {
                self.full_swipe_flick_velocity = Some(v);
                self.full_swipe_flick_min_distance = min_distance.max(0.0);
            }
            _ => {
                self.full_swipe_flick_velocity = None;
                self.full_swipe_flick_min_distance = 0.0;
            }
        }
    }
    /// Builder form of [`Self::set_full_swipe_flick`].
    #[must_use]
    pub fn with_full_swipe_flick(mut self, velocity: f32, min_distance: f32) -> Self {
        self.set_full_swipe_flick(Some(velocity), min_distance);
        self
    }

    fn reset_velocity(&mut self) {
        self.last_dx = 0.0;
        self.last_time = 0.0;
        self.last_move_time = 0.0;
        self.has_velocity = false;
        self.flick_commit_velocity = 0.0;
        self.has_flick_velocity = false;
    }

    fn record_velocity(&mut self, dx: f32, now: f64, prev_v: f32) -> f32 {
        let (dt, delta) = (now - self.last_time, dx - self.last_dx);
        if dt.is_nan() || dt < 0.0 {
            return prev_v;
        }
        let since_last_move = now - self.last_move_time;
        if dt > STALE_VELOCITY_DT || since_last_move > STALE_VELOCITY_DT {
            self.has_velocity = false;
        }
        if dt > FLICK_COMMIT_STALE_VELOCITY_DT || since_last_move > FLICK_COMMIT_STALE_VELOCITY_DT {
            self.flick_commit_velocity = 0.0;
            self.has_flick_velocity = false;
        }
        let v = if dt >= MIN_VELOCITY_DT && delta.abs() > f32::EPSILON {
            let inst = delta / dt as f32;
            let blended = if self.has_velocity {
                VELOCITY_EMA_ALPHA * inst + (1.0 - VELOCITY_EMA_ALPHA) * prev_v
            } else {
                inst
            };
            self.flick_commit_velocity = if self.has_flick_velocity {
                VELOCITY_EMA_ALPHA * inst + (1.0 - VELOCITY_EMA_ALPHA) * self.flick_commit_velocity
            } else {
                inst
            };
            self.has_velocity = true;
            self.has_flick_velocity = true;
            self.last_move_time = now;
            blended
        } else if self.has_velocity {
            prev_v
        } else {
            0.0
        };
        if delta.abs() > f32::EPSILON || dt >= MIN_VELOCITY_DT {
            self.last_dx = dx;
            self.last_time = now;
        }
        v
    }

    fn clamp_offset(&self, raw: f32, bounds: SwipeRowBounds) -> f32 {
        let row_w = finite_nonneg(bounds.row_width, 0.0);
        let clamp_mag = |mag: f32, side: SwipeSide| {
            let tray = bounds.tray_width(side);
            if tray <= 0.0 {
                0.0
            } else if bounds.allows_full_swipe(side) {
                mag.min(row_w)
            } else if mag > tray {
                tray + rubber_band(mag - tray, self.config.overswipe_limit)
            } else {
                mag
            }
        };
        if raw > 0.0 {
            clamp_mag(raw, SwipeSide::Leading)
        } else if raw < 0.0 {
            -clamp_mag(-raw, SwipeSide::Trailing)
        } else {
            0.0
        }
    }
}

impl<Id: Clone + PartialEq> SwipeState<Id> {
    pub fn is_open(&self, id: &Id) -> bool {
        matches!(&self.phase, SwipePhase::Open { id: cur, .. } if cur == id)
    }
    pub fn is_dragging(&self, id: &Id) -> bool {
        matches!(&self.phase, SwipePhase::Dragging { id: cur, .. } if cur == id)
    }
    pub fn offset_for(&self, id: &Id) -> f32 {
        match &self.phase {
            SwipePhase::Dragging { id: cur, offset, .. } | SwipePhase::Open { id: cur, offset, .. }
                if cur == id => *offset,
            _ => 0.0,
        }
    }
    pub fn physical_offset_for(&self, id: &Id, rtl: bool) -> f32 {
        let off = self.offset_for(id);
        if rtl { -off } else { off }
    }
    pub fn armed_side(&self, id: &Id) -> Option<SwipeSide> {
        match &self.phase {
            SwipePhase::Dragging { id: cur, full_swipe_armed, .. } if cur == id => *full_swipe_armed,
            _ => None,
        }
    }
    pub fn context_menu_for(&self, id: &Id) -> Option<[f32; 2]> {
        self.menu.as_ref().filter(|m| &m.id == id).map(|m| m.point)
    }
    #[must_use]
    pub fn close(&mut self) -> Effects<SwipeEffect<Id>> { self.step(SwipeEvent::Close) }
    #[must_use]
    pub fn close_row(&mut self, id: Id) -> Effects<SwipeEffect<Id>> { self.step(SwipeEvent::CloseRow(id)) }
    #[must_use]
    pub fn open_context_menu(&mut self, id: Id, point: [f32; 2]) -> Effects<SwipeEffect<Id>> {
        self.step(SwipeEvent::OpenContextMenu { id, point })
    }
    #[must_use]
    pub fn close_context_menu(&mut self) -> Effects<SwipeEffect<Id>> {
        self.step(SwipeEvent::CloseContextMenu)
    }

    /// Advances the state machine deterministically on `event`.
    #[must_use]
    pub fn step(&mut self, event: SwipeEvent<Id>) -> Effects<SwipeEffect<Id>> {
        match event {
            SwipeEvent::DragStart { id, now, .. } => {
                let mut fx = Effects::none();
                if let Some(m) = self.menu.take() { fx.push(SwipeEffect::ContextMenuClosed(m.id)); }
                let (start_offset, start_side) = match &self.phase {
                    SwipePhase::Open { id: open_id, side, offset } if open_id == &id => (*offset, Some(*side)),
                    SwipePhase::Open { id: old, .. } | SwipePhase::Dragging { id: old, .. } => {
                        fx.push(SwipeEffect::Closed(old.clone()));
                        (0.0, None)
                    }
                    SwipePhase::Closed => (0.0, None),
                };
                let t = finite_time(now);
                self.phase = SwipePhase::Dragging {
                    id, offset: start_offset, start_offset, start_side, velocity: 0.0, full_swipe_armed: None,
                };
                self.last_dx = 0.0;
                self.last_time = t;
                self.last_move_time = t;
                self.has_velocity = false;
                self.flick_commit_velocity = 0.0;
                self.has_flick_velocity = false;
                fx
            }
            SwipeEvent::DragMove { id, logical_dx, bounds, now } => {
                let SwipePhase::Dragging { id: ref cur, start_offset, start_side, velocity, full_swipe_armed, .. } = self.phase else {
                    return Effects::none();
                };
                if cur != &id { return Effects::none(); }
                let (dx, t) = (finite_delta(logical_dx), finite_time(now));
                let next_v = self.record_velocity(dx, t, velocity);
                let offset = self.clamp_offset(start_offset + dx, bounds);
                let mut fx = Effects::none();
                let armed =
                    self.update_latch(&id, offset, start_offset, bounds, full_swipe_armed, &mut fx);
                self.phase = SwipePhase::Dragging {
                    id, offset, start_offset, start_side, velocity: next_v, full_swipe_armed: armed,
                };
                fx
            }
            SwipeEvent::DragEnd { id, logical_dx, bounds, now } => {
                let SwipePhase::Dragging { id: ref cur, start_offset, start_side, velocity, full_swipe_armed, .. } = self.phase else {
                    return Effects::none();
                };
                if cur != &id { return Effects::none(); }
                let (dx, t) = (finite_delta(logical_dx), finite_time(now));
                let pause_before_release = t - self.last_move_time;
                let paused_before_release = pause_before_release > STALE_VELOCITY_DT;
                let paused_for_flick_commit =
                    pause_before_release > FLICK_COMMIT_STALE_VELOCITY_DT;
                let next_v = self.record_velocity(dx, t, velocity);
                let since_move = t - self.last_move_time;
                let fresh_v = if !paused_before_release
                    && self.has_velocity
                    && since_move <= STALE_VELOCITY_DT
                {
                    next_v
                } else {
                    0.0
                };
                let flick_commit_v = if !paused_for_flick_commit
                    && self.has_flick_velocity
                    && since_move <= FLICK_COMMIT_STALE_VELOCITY_DT
                {
                    self.flick_commit_velocity
                } else {
                    0.0
                };
                self.reset_velocity();
                let offset = self.clamp_offset(start_offset + dx, bounds);
                let mut fx = Effects::none();
                let armed =
                    self.update_latch(&id, offset, start_offset, bounds, full_swipe_armed, &mut fx);
                if let Some(side) = armed {
                    self.phase = SwipePhase::Closed;
                    fx.push(SwipeEffect::Committed { id, side });
                    return fx;
                }
                if let Some(side) = self.flick_commit_side(offset, start_offset, flick_commit_v, bounds) {
                    self.phase = SwipePhase::Closed;
                    fx.push(SwipeEffect::FullSwipeArmed { id: id.clone(), side });
                    fx.push(SwipeEffect::Committed { id, side });
                    return fx;
                }
                let settle_side = |side: SwipeSide, mag: f32, signed_v: f32| -> Option<f32> {
                    let tray = bounds.tray_width(side);
                    if tray <= 0.0 { return None; }
                    let flick = self.config.flick_velocity;
                    let open = signed_v >= flick || (signed_v > -flick && mag >= tray * self.config.reveal_threshold);
                    open.then_some(tray)
                };
                if offset > 0.0 && let Some(w) = settle_side(SwipeSide::Leading, offset, fresh_v) {
                    self.phase = SwipePhase::Open { id: id.clone(), side: SwipeSide::Leading, offset: w };
                    if start_side != Some(SwipeSide::Leading) { fx.push(SwipeEffect::Opened { id, side: SwipeSide::Leading }); }
                    return fx;
                }
                if offset < 0.0 && let Some(w) = settle_side(SwipeSide::Trailing, -offset, -fresh_v) {
                    self.phase = SwipePhase::Open { id: id.clone(), side: SwipeSide::Trailing, offset: -w };
                    if start_side != Some(SwipeSide::Trailing) { fx.push(SwipeEffect::Opened { id, side: SwipeSide::Trailing }); }
                    return fx;
                }
                self.phase = SwipePhase::Closed;
                if start_side.is_some() { fx.push(SwipeEffect::Closed(id)); }
                fx
            }
            SwipeEvent::DragCancel { id } => {
                let SwipePhase::Dragging { id: ref cur, start_offset, start_side, full_swipe_armed, .. } = self.phase else {
                    return Effects::none();
                };
                if cur != &id { return Effects::none(); }
                self.reset_velocity();
                let mut fx = Effects::none();
                if let Some(side) = full_swipe_armed { fx.push(SwipeEffect::FullSwipeDisarmed { id: id.clone(), side }); }
                self.phase = match start_side {
                    Some(side) => SwipePhase::Open { id, side, offset: start_offset },
                    None => SwipePhase::Closed,
                };
                fx
            }
            SwipeEvent::Open { id, side, width } => {
                let w = finite_nonneg(width, 0.0);
                if w <= 0.0 { return self.close_row(id); }
                let mut fx = Effects::none();
                let same = matches!(&self.phase, SwipePhase::Open { id: c, side: s, .. } if c == &id && *s == side);
                match &self.phase {
                    SwipePhase::Open { id: c, .. } | SwipePhase::Dragging { id: c, .. } if c != &id => {
                        fx.push(SwipeEffect::Closed(c.clone()));
                    }
                    _ => {}
                }
                self.reset_velocity();
                let offset = match side { SwipeSide::Leading => w, SwipeSide::Trailing => -w };
                self.phase = SwipePhase::Open { id: id.clone(), side, offset };
                if !same { fx.push(SwipeEffect::Opened { id, side }); }
                fx
            }
            SwipeEvent::Close => {
                self.reset_velocity();
                match std::mem::take(&mut self.phase) {
                    SwipePhase::Open { id, .. } | SwipePhase::Dragging { id, .. } => Effects::one(SwipeEffect::Closed(id)),
                    SwipePhase::Closed => Effects::none(),
                }
            }
            SwipeEvent::CloseRow(id) => {
                let hit = matches!(&self.phase, SwipePhase::Open { id: c, .. } | SwipePhase::Dragging { id: c, .. } if c == &id);
                if hit {
                    self.reset_velocity();
                    self.phase = SwipePhase::Closed;
                    Effects::one(SwipeEffect::Closed(id))
                } else {
                    Effects::none()
                }
            }
            SwipeEvent::OpenContextMenu { id, point } => {
                let pt = [finite_delta(point[0]), finite_delta(point[1])];
                let mut fx = Effects::none();
                if let SwipePhase::Open { id: old, .. } | SwipePhase::Dragging { id: old, .. } = std::mem::take(&mut self.phase) {
                    self.reset_velocity();
                    fx.push(SwipeEffect::Closed(old));
                }
                if let Some(prev) = self.menu.replace(SwipeContextMenu { id: id.clone(), point: pt }) && prev.id != id {
                    fx.push(SwipeEffect::ContextMenuClosed(prev.id));
                }
                fx.push(SwipeEffect::ContextMenuOpened(id));
                fx
            }
            SwipeEvent::CloseContextMenu => match self.menu.take() {
                Some(prev) => Effects::one(SwipeEffect::ContextMenuClosed(prev.id)),
                None => Effects::none(),
            },
        }
    }

    fn flick_commit_side(
        &self,
        offset: f32,
        start_offset: f32,
        fresh_v: f32,
        bounds: SwipeRowBounds,
    ) -> Option<SwipeSide> {
        let commit_v = self.full_swipe_flick_velocity?;
        if !fresh_v.is_finite() {
            return None;
        }
        let (side, mag, signed_delta, signed_v) = if offset > 0.0 {
            (SwipeSide::Leading, offset, offset - start_offset, fresh_v)
        } else if offset < 0.0 {
            (SwipeSide::Trailing, -offset, start_offset - offset, -fresh_v)
        } else {
            return None;
        };
        (bounds.allows_full_swipe(side)
            && signed_v >= commit_v
            && mag.min(signed_delta) >= self.full_swipe_flick_min_distance)
            .then_some(side)
    }

    fn latch_thresholds(
        &self,
        bounds: SwipeRowBounds,
        side: SwipeSide,
        start_offset: f32,
    ) -> (f32, f32) {
        let base_arm = self.full_swipe_distance_for(bounds, side);
        let start_mag = match side {
            SwipeSide::Leading => start_offset.max(0.0),
            SwipeSide::Trailing => (-start_offset).max(0.0),
        };
        if start_mag < base_arm || !base_arm.is_finite() {
            return (base_arm, self.full_swipe_disarm_distance_for(bounds, side));
        }
        // Drag began already at or past `base_arm` on `side` (e.g. closing an open 76 pt tray when
        // `full_swipe_distance` is 64 pt): require deliberate outward travel past `start_mag`.
        let w = finite_nonneg(bounds.row_width, 0.0);
        let arm = (start_mag + base_arm).min(w);
        if arm <= start_mag {
            return (f32::INFINITY, f32::INFINITY);
        }
        let hyst = finite_clamp(
            self.config.full_swipe_hysteresis,
            0.0,
            0.25,
            DEFAULT_FULL_SWIPE_HYSTERESIS,
        );
        (arm, (arm * (1.0 - hyst)).max(start_mag))
    }

    fn update_latch(
        &self,
        id: &Id,
        offset: f32,
        start_offset: f32,
        bounds: SwipeRowBounds,
        current: Option<SwipeSide>,
        fx: &mut Effects<SwipeEffect<Id>>,
    ) -> Option<SwipeSide> {
        let mut armed = current;
        if let Some(side) = armed {
            let (_, disarm) = self.latch_thresholds(bounds, side, start_offset);
            let mag = match side {
                SwipeSide::Leading => offset,
                SwipeSide::Trailing => -offset,
            };
            if !bounds.allows_full_swipe(side) || mag < disarm {
                fx.push(SwipeEffect::FullSwipeDisarmed { id: id.clone(), side });
                armed = None;
            }
        }
        if armed.is_none() {
            let cand = if offset > 0.0 {
                Some((SwipeSide::Leading, offset))
            } else if offset < 0.0 {
                Some((SwipeSide::Trailing, -offset))
            } else {
                None
            };
            if let Some((side, mag)) = cand
                && bounds.allows_full_swipe(side)
                && mag >= self.latch_thresholds(bounds, side, start_offset).0
            {
                fx.push(SwipeEffect::FullSwipeArmed { id: id.clone(), side });
                armed = Some(side);
            }
        }
        armed
    }
}