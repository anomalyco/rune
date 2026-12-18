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
/// Default minimum swipe travel (logical points) required before a fast flick commits the first action.
pub const DEFAULT_FLICK_COMMIT_MIN_DISTANCE: f32 = 24.0;
/// Default rubber-band overswipe limit (logical points) when full-swipe is disabled.
pub const DEFAULT_OVERSWIPE_LIMIT: f32 = 48.0;

const MIN_VELOCITY_DT: f64 = 1e-4;
const STALE_VELOCITY_DT: f64 = 0.12;
const VELOCITY_EMA_ALPHA: f32 = 0.65;
const FULL_SWIPE_TRAY_CLEARANCE: f32 = 24.0;
const MAX_FULL_SWIPE_FRACTION: f32 = 0.90;

fn finite_nonneg(v: f32, fallback: f32) -> f32 { if v.is_finite() { v.max(0.0) } else { fallback } }
fn finite_pos(v: Option<f32>) -> Option<f32> { v.filter(|p| p.is_finite() && *p > 0.0) }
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
    /// Optional full-swipe arm/commit distance in logical points. When `Some(d)` with finite
    /// `d > 0.0`, replaces [`Self::full_swipe_fraction`] and the tray-width clearance floor.
    pub full_swipe_distance: Option<f32>,
    pub full_swipe_hysteresis: f32,
    pub flick_velocity: f32,
    /// Optional release velocity (points/second) at or above which a flick commits the first
    /// full-swipe action once travel reaches [`Self::flick_commit_min_distance`]. `None` disables
    /// flick-to-commit so fast flicks only snap the tray open.
    pub flick_commit_velocity: Option<f32>,
    /// Minimum swipe travel (logical points) required before a release at or above
    /// [`Self::flick_commit_velocity`] commits the first action.
    pub flick_commit_min_distance: f32,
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
            full_swipe_distance: None,
            full_swipe_hysteresis: DEFAULT_FULL_SWIPE_HYSTERESIS,
            flick_velocity: DEFAULT_SWIPE_VELOCITY,
            flick_commit_velocity: None,
            flick_commit_min_distance: DEFAULT_FLICK_COMMIT_MIN_DISTANCE,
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
    /// Sets a fixed full-swipe arm/commit distance in logical points, replacing
    /// [`Self::full_swipe_fraction`] and the tray-width floor. Non-finite or `<= 0.0` values
    /// clear the override (`None`).
    pub fn full_swipe_distance(mut self, points: Option<f32>) -> Self {
        self.full_swipe_distance = finite_pos(points);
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
    /// Sets the release velocity (points/second) at or above which a flick commits the first
    /// full-swipe action once travel reaches [`Self::flick_commit_min_distance`]. Non-finite
    /// or `<= 0.0` values disable flick-to-commit (`None`).
    pub fn flick_commit_velocity(mut self, velocity: Option<f32>) -> Self {
        self.flick_commit_velocity = finite_pos(velocity);
        self
    }
    /// Sets the minimum swipe travel (logical points) required before a fast flick commits.
    pub fn flick_commit_min_distance(mut self, points: f32) -> Self {
        self.flick_commit_min_distance = finite_nonneg(points, DEFAULT_FLICK_COMMIT_MIN_DISTANCE);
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
        if let Some(points) = finite_pos(config.full_swipe_distance) {
            return points.min(cap);
        }
        let frac = finite_clamp(
            config.full_swipe_fraction,
            0.25,
            MAX_FULL_SWIPE_FRACTION,
            DEFAULT_FULL_SWIPE_FRACTION,
        );
        let min_past_tray = (self.tray_width(side) + FULL_SWIPE_TRAY_CLEARANCE).min(cap);
        (w * frac).max(min_past_tray).min(cap)
    }
    /// Positive swipe magnitude below which an armed full-swipe disarms (with hysteresis).
    pub fn full_swipe_disarm_distance(&self, config: &SwipeConfig, side: SwipeSide) -> f32 {
        let w = finite_nonneg(self.row_width, 0.0);
        let arm = self.full_swipe_distance(config, side);
        if !arm.is_finite() { return f32::INFINITY; }
        let hyst = finite_clamp(config.full_swipe_hysteresis, 0.0, 0.25, DEFAULT_FULL_SWIPE_HYSTERESIS);
        if finite_pos(config.full_swipe_distance).is_some() {
            (arm * (1.0 - hyst)).max(0.0)
        } else {
            (arm - w * hyst).max(self.tray_width(side).min(arm))
        }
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

    fn reset_velocity(&mut self) {
        self.last_dx = 0.0;
        self.last_time = 0.0;
        self.last_move_time = 0.0;
        self.has_velocity = false;
    }

    fn record_velocity(&mut self, dx: f32, now: f64, prev_v: f32) -> f32 {
        let (dt, delta) = (now - self.last_time, dx - self.last_dx);
        if dt.is_nan() || dt < 0.0 {
            return prev_v;
        }
        let v = if dt >= MIN_VELOCITY_DT && delta.abs() > f32::EPSILON {
            let inst = delta / dt as f32;
            let blended = if self.has_velocity {
                VELOCITY_EMA_ALPHA * inst + (1.0 - VELOCITY_EMA_ALPHA) * prev_v
            } else {
                inst
            };
            self.has_velocity = true;
            self.last_move_time = now;
            blended
        } else if dt >= STALE_VELOCITY_DT {
            self.has_velocity = false;
            0.0
        } else {
            prev_v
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
                let armed = self.update_latch(&id, offset, (start_offset, start_side), bounds, full_swipe_armed, &mut fx);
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
                let next_v = self.record_velocity(dx, t, velocity);
                let fresh_v = if self.has_velocity && (t - self.last_move_time) <= STALE_VELOCITY_DT { next_v } else { 0.0 };
                self.reset_velocity();
                let offset = self.clamp_offset(start_offset + dx, bounds);
                let mut fx = Effects::none();
                let armed = self.update_latch(&id, offset, (start_offset, start_side), bounds, full_swipe_armed, &mut fx);
                if let Some(side) = armed {
                    self.phase = SwipePhase::Closed;
                    fx.push(SwipeEffect::Committed { id, side });
                    return fx;
                }
                if full_swipe_armed.is_none()
                    && let Some(commit_v) = finite_pos(self.config.flick_commit_velocity)
                {
                    let min_dist = finite_nonneg(
                        self.config.flick_commit_min_distance,
                        DEFAULT_FLICK_COMMIT_MIN_DISTANCE,
                    );
                    let flick_side = if offset > 0.0 {
                        Some((SwipeSide::Leading, offset, dx, fresh_v))
                    } else if offset < 0.0 {
                        Some((SwipeSide::Trailing, -offset, -dx, -fresh_v))
                    } else {
                        None
                    };
                    if let Some((side, mag, signed_dx, signed_v)) = flick_side
                        && bounds.allows_full_swipe(side)
                        && signed_v >= commit_v
                        && mag >= min_dist
                        && signed_dx >= min_dist
                    {
                        self.phase = SwipePhase::Closed;
                        fx.push(SwipeEffect::FullSwipeArmed { id: id.clone(), side });
                        fx.push(SwipeEffect::Committed { id, side });
                        return fx;
                    }
                }
                let settle_side = |side: SwipeSide, mag: f32, signed_v: f32| -> Option<f32> {
                    let tray = bounds.tray_width(side);
                    if tray <= 0.0 { return None; }
                    let flick = finite_nonneg(self.config.flick_velocity, DEFAULT_SWIPE_VELOCITY);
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

    fn effective_latch_distances(
        &self,
        bounds: SwipeRowBounds,
        side: SwipeSide,
        start: (f32, Option<SwipeSide>),
    ) -> (f32, f32) {
        let base_arm = bounds.full_swipe_distance(&self.config, side);
        let base_disarm = bounds.full_swipe_disarm_distance(&self.config, side);
        let (start_offset, start_side) = start;
        if finite_pos(self.config.full_swipe_distance).is_some() && start_side == Some(side) {
            let start_mag = match side {
                SwipeSide::Leading => start_offset.max(0.0),
                SwipeSide::Trailing => (-start_offset).max(0.0),
            };
            let w = finite_nonneg(bounds.row_width, 0.0);
            let cap = w * MAX_FULL_SWIPE_FRACTION;
            let raw = start_mag + FULL_SWIPE_TRAY_CLEARANCE;
            let min_from_open = if cap > start_mag {
                raw.min(cap)
            } else if w > start_mag {
                raw.min(w)
            } else {
                f32::INFINITY
            };
            if min_from_open > base_arm {
                let hyst = finite_clamp(
                    self.config.full_swipe_hysteresis,
                    0.0,
                    0.25,
                    DEFAULT_FULL_SWIPE_HYSTERESIS,
                );
                let disarm = if min_from_open.is_finite() {
                    (min_from_open * (1.0 - hyst)).max(start_mag)
                } else {
                    f32::INFINITY
                };
                return (min_from_open, disarm);
            }
        }
        (base_arm, base_disarm)
    }

    fn update_latch(
        &self,
        id: &Id,
        offset: f32,
        start: (f32, Option<SwipeSide>),
        bounds: SwipeRowBounds,
        current: Option<SwipeSide>,
        fx: &mut Effects<SwipeEffect<Id>>,
    ) -> Option<SwipeSide> {
        let mut armed = current;
        if let Some(side) = armed {
            let (_, disarm) = self.effective_latch_distances(bounds, side, start);
            let mag = match side { SwipeSide::Leading => offset, SwipeSide::Trailing => -offset };
            if !bounds.allows_full_swipe(side) || mag < disarm {
                fx.push(SwipeEffect::FullSwipeDisarmed { id: id.clone(), side });
                armed = None;
            }
        }
        if armed.is_none() {
            let cand = if offset > 0.0 { Some((SwipeSide::Leading, offset)) }
                else if offset < 0.0 { Some((SwipeSide::Trailing, -offset)) }
                else { None };
            if let Some((side, mag)) = cand
                && bounds.allows_full_swipe(side)
                && mag >= self.effective_latch_distances(bounds, side, start).0
            {
                fx.push(SwipeEffect::FullSwipeArmed { id: id.clone(), side });
                armed = Some(side);
            }
        }
        armed
    }
}