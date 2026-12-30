//! Headless bottom sheet state machine, detent geometry, and key helpers.
//!
//! Models an open/closed bottom sheet with `Medium` and `Large` detents, interactive vertical
//! drag-to-detent and drag-to-dismiss with EMA velocity tracking, keyboard-inset and safe-area
//! layout clamping, and explicit desktop-width presentation resolution defaulting to
//! [`SheetDesktopPresentation::Dialog`].
//!
//! Stepped deterministically via [`SheetState::step`] with zero wall-clock calls (`Tx::clock`
//! seconds are supplied by the caller) and zero visual chrome or design tokens.

use rune::machine::Effects;

#[cfg(test)]
#[path = "sheet_tests.rs"]
mod tests;

/// Default height fraction of the viewport used by [`SheetDetent::Medium`].
pub const DEFAULT_MEDIUM_FRACTION: f32 = 0.50;
/// Default height fraction of the viewport used by [`SheetDetent::Large`].
pub const DEFAULT_LARGE_FRACTION: f32 = 0.92;
/// Default minimum viewport width (logical points) considered a desktop width.
pub const DEFAULT_DESKTOP_BREAKPOINT: f32 = 640.0;
/// Default vertical release velocity (points/second) that steps between adjacent detents.
pub const DEFAULT_SNAP_VELOCITY: f32 = 350.0;
/// Default downward release velocity (points/second) that fast-flick dismisses the sheet.
pub const DEFAULT_DISMISS_VELOCITY: f32 = 600.0;
/// Default fraction of the lowest detent height dragged downward to dismiss on a slow release.
pub const DEFAULT_DISMISS_FRACTION: f32 = 0.35;
/// Default minimum clearance (logical points) below the top safe-area inset at maximum height.
pub const DEFAULT_TOP_MARGIN: f32 = 12.0;

const MIN_DETENT_FRACTION: f32 = 0.15;
const MAX_RUBBER_BAND: f32 = 56.0;
const MIN_VELOCITY_DT: f64 = 1e-4;
const STALE_VELOCITY_DT: f64 = 0.12;
const VELOCITY_EMA_ALPHA: f32 = 0.65;

fn finite_nonneg(v: f32, fallback: f32) -> f32 { if v.is_finite() { v.max(0.0) } else { fallback } }
fn finite_clamp(v: f32, lo: f32, hi: f32, fb: f32) -> f32 { if v.is_finite() { v.clamp(lo, hi) } else { fb } }
fn finite_time(now: f64) -> f64 { if now.is_finite() { now } else { 0.0 } }
fn finite_delta(v: f32) -> f32 { if v.is_finite() { v } else { 0.0 } }

/// Smooth bounded hyperbolic resistance past a detent ceiling or non-dismissible floor.
fn rubber_band(excess: f32, limit: f32) -> f32 {
    if !excess.is_finite() || excess <= 0.0 || limit <= 0.0 { 0.0 } else { (excess * limit) / (excess + limit) }
}

/// Standard sheet panel sub-element key: `{key}-sheet`.
pub fn sheet_key(key: &str) -> String { [key, "-sheet"].concat() }
/// Standard sheet layer container sub-element key: `{key}-layer`.
pub fn sheet_layer_key(key: &str) -> String { [key, "-layer"].concat() }
/// Standard sheet grabber handle sub-element key: `{key}-grabber`.
pub fn sheet_grabber_key(key: &str) -> String { [key, "-grabber"].concat() }

/// Resting height stop for a bottom sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SheetDetent {
    /// Half-height resting stop (defaults to [`DEFAULT_MEDIUM_FRACTION`] of viewport height).
    #[default]
    Medium,
    /// Full-height resting stop (defaults to [`DEFAULT_LARGE_FRACTION`], clamped below safe area).
    Large,
}

impl SheetDetent {
    /// Returns the configured viewport height fraction for this detent.
    pub fn fraction(self, config: &SheetConfig) -> f32 {
        match self {
            Self::Medium => config.medium_fraction,
            Self::Large => config.large_fraction,
        }
    }

    /// Computes the resting panel height in logical points clamped above the keyboard and below
    /// the top safe area.
    pub fn height(self, metrics: SheetMetrics, config: &SheetConfig) -> f32 {
        let max_h = metrics.max_sheet_height(config.top_margin);
        let viewport_height = finite_nonneg(metrics.viewport_height, 0.0);
        let (med, large) = config.sanitized_fractions();
        let frac = match self {
            Self::Medium => med,
            Self::Large => large,
        };
        (viewport_height * frac).clamp(0.0, max_h)
    }
}

/// Explicit presentation used when viewport width meets or exceeds
/// [`SheetConfig::desktop_breakpoint`]. Defaults to [`Self::Dialog`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SheetDesktopPresentation {
    /// Centered modal dialog on desktop widths (default).
    #[default]
    Dialog,
    /// Anchored popover on desktop widths (falls back to `Dialog` when no trigger is supplied).
    Popover,
    /// Keep bottom sheet presentation on desktop widths.
    Sheet,
}

/// Resolved presentation kind for a concrete viewport width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SheetPresentation {
    /// Bottom sheet rising from the bottom edge with detents and grabber.
    Sheet,
    /// Centered modal dialog.
    Dialog,
    /// Anchored popover next to the trigger element.
    Popover,
}

/// Configuration for bottom sheet detents, drag thresholds, and desktop presentation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SheetConfig {
    pub medium_fraction: f32,
    pub large_fraction: f32,
    pub allow_medium: bool,
    pub allow_large: bool,
    pub dismissible: bool,
    pub desktop_breakpoint: f32,
    pub desktop_presentation: SheetDesktopPresentation,
    pub snap_velocity: f32,
    pub dismiss_velocity: f32,
    pub dismiss_fraction: f32,
    pub top_margin: f32,
}

impl Default for SheetConfig {
    fn default() -> Self {
        Self {
            medium_fraction: DEFAULT_MEDIUM_FRACTION,
            large_fraction: DEFAULT_LARGE_FRACTION,
            allow_medium: true,
            allow_large: true,
            dismissible: true,
            desktop_breakpoint: DEFAULT_DESKTOP_BREAKPOINT,
            desktop_presentation: SheetDesktopPresentation::Dialog,
            snap_velocity: DEFAULT_SNAP_VELOCITY,
            dismiss_velocity: DEFAULT_DISMISS_VELOCITY,
            dismiss_fraction: DEFAULT_DISMISS_FRACTION,
            top_margin: DEFAULT_TOP_MARGIN,
        }
    }
}

impl SheetConfig {
    /// Sets the viewport height fraction for [`SheetDetent::Medium`] (`0.15..=0.95`).
    pub fn medium_fraction(mut self, fraction: f32) -> Self {
        self.medium_fraction = finite_clamp(fraction, MIN_DETENT_FRACTION, 0.95, DEFAULT_MEDIUM_FRACTION);
        if self.large_fraction < self.medium_fraction { self.large_fraction = self.medium_fraction; }
        self
    }
    /// Sets the viewport height fraction for [`SheetDetent::Large`] (`medium_fraction..=1.0`).
    pub fn large_fraction(mut self, fraction: f32) -> Self {
        let lo = finite_clamp(self.medium_fraction, MIN_DETENT_FRACTION, 0.95, DEFAULT_MEDIUM_FRACTION);
        self.large_fraction = finite_clamp(fraction, lo, 1.0, DEFAULT_LARGE_FRACTION.max(lo));
        self
    }
    fn sanitized_fractions(&self) -> (f32, f32) {
        let med = finite_clamp(self.medium_fraction, MIN_DETENT_FRACTION, 0.95, DEFAULT_MEDIUM_FRACTION);
        let large = finite_clamp(self.large_fraction, med, 1.0, DEFAULT_LARGE_FRACTION.max(med));
        (med, large)
    }
    /// Enables the listed detents (an empty slice keeps both enabled).
    pub fn detents(mut self, detents: &[SheetDetent]) -> Self {
        let med = detents.contains(&SheetDetent::Medium);
        let large = detents.contains(&SheetDetent::Large);
        if !med && !large {
            self.allow_medium = true;
            self.allow_large = true;
        } else {
            self.allow_medium = med;
            self.allow_large = large;
        }
        self
    }
    /// Sets whether the sheet can be dismissed interactively (default `true`).
    pub fn dismissible(mut self, dismissible: bool) -> Self { self.dismissible = dismissible; self }
    /// Sets the desktop presentation breakpoint in logical points (default `640.0`).
    pub fn desktop_breakpoint(mut self, width: f32) -> Self {
        self.desktop_breakpoint = finite_nonneg(width, DEFAULT_DESKTOP_BREAKPOINT);
        self
    }
    /// Sets the explicit desktop presentation mode (default [`SheetDesktopPresentation::Dialog`]).
    pub fn desktop_presentation(mut self, mode: SheetDesktopPresentation) -> Self {
        self.desktop_presentation = mode;
        self
    }
    /// Sets the vertical release velocity threshold (points/second) for detent stepping.
    pub fn snap_velocity(mut self, velocity: f32) -> Self {
        self.snap_velocity = finite_nonneg(velocity, DEFAULT_SNAP_VELOCITY);
        self
    }
    /// Sets the downward release velocity threshold (points/second) for fast-flick dismissal.
    pub fn dismiss_velocity(mut self, velocity: f32) -> Self {
        self.dismiss_velocity = finite_nonneg(velocity, DEFAULT_DISMISS_VELOCITY);
        self
    }
    /// Sets the downward travel fraction (`0.05..=0.95`) of the lowest detent to dismiss slowly.
    pub fn dismiss_fraction(mut self, fraction: f32) -> Self {
        self.dismiss_fraction = finite_clamp(fraction, 0.05, 0.95, DEFAULT_DISMISS_FRACTION);
        self
    }
    /// Sets the minimum clearance (logical points) below the top safe-area inset.
    pub fn top_margin(mut self, points: f32) -> Self {
        self.top_margin = finite_nonneg(points, DEFAULT_TOP_MARGIN);
        self
    }
    /// Returns `true` when both `Medium` and `Large` detents are enabled.
    pub fn has_both_detents(&self) -> bool { self.allow_medium && self.allow_large }
    /// Returns the lowest enabled detent (`Medium` if enabled, else `Large`).
    pub fn lowest_detent(&self) -> SheetDetent {
        if self.allow_medium || !self.allow_large { SheetDetent::Medium } else { SheetDetent::Large }
    }
    /// Returns the highest enabled detent (`Large` if enabled, else `Medium`).
    pub fn highest_detent(&self) -> SheetDetent {
        if self.allow_large || !self.allow_medium { SheetDetent::Large } else { SheetDetent::Medium }
    }
    /// Clamps `detent` to an enabled detent.
    pub fn clamp_detent(&self, detent: SheetDetent) -> SheetDetent {
        match detent {
            SheetDetent::Medium if self.allow_medium => SheetDetent::Medium,
            SheetDetent::Large if self.allow_large => SheetDetent::Large,
            _ => self.lowest_detent(),
        }
    }
    /// Resolves which presentation to render for `viewport_width` (logical points).
    pub fn resolve_presentation(&self, viewport_width: f32) -> SheetPresentation {
        if finite_nonneg(viewport_width, 0.0) < self.desktop_breakpoint {
            return SheetPresentation::Sheet;
        }
        match self.desktop_presentation {
            SheetDesktopPresentation::Dialog => SheetPresentation::Dialog,
            SheetDesktopPresentation::Popover => SheetPresentation::Popover,
            SheetDesktopPresentation::Sheet => SheetPresentation::Sheet,
        }
    }
}

/// Sanitized window geometry read from `Cx` (`window_size`, `safe_area`, `keyboard_inset`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SheetMetrics {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub safe_top: f32,
    pub safe_right: f32,
    pub safe_bottom: f32,
    pub safe_left: f32,
    pub keyboard_inset: f32,
}

impl SheetMetrics {
    /// Builds sanitized metrics from `(w, h)`, `safe_area` `[top, right, bottom, left]`, and
    /// `keyboard_inset`. Non-finite and negative values clamp to `0.0`.
    pub fn new(viewport: (f32, f32), safe_area: [f32; 4], keyboard_inset: f32) -> Self {
        Self {
            viewport_width: finite_nonneg(viewport.0, 0.0),
            viewport_height: finite_nonneg(viewport.1, 0.0),
            safe_top: finite_nonneg(safe_area[0], 0.0),
            safe_right: finite_nonneg(safe_area[1], 0.0),
            safe_bottom: finite_nonneg(safe_area[2], 0.0),
            safe_left: finite_nonneg(safe_area[3], 0.0),
            keyboard_inset: finite_nonneg(keyboard_inset, 0.0),
        }
    }
    /// Effective bottom inset (`max(safe_bottom, keyboard_inset)`).
    pub fn bottom_inset(&self) -> f32 { self.safe_bottom.max(self.keyboard_inset) }
    /// Maximum resting height available above `keyboard_inset` and below `safe_top + top_margin`.
    pub fn max_sheet_height(&self, top_margin: f32) -> f32 {
        let viewport_height = finite_nonneg(self.viewport_height, 0.0);
        let safe_top = finite_nonneg(self.safe_top, 0.0);
        let margin = finite_nonneg(top_margin, 0.0);
        let keyboard_inset = finite_nonneg(self.keyboard_inset, 0.0);
        finite_nonneg(viewport_height - safe_top - margin - keyboard_inset, 0.0)
    }
    /// Computes resting layout heights and safe-area content padding for `detent`.
    pub fn layout(&self, detent: SheetDetent, config: &SheetConfig) -> SheetLayout {
        let viewport_height = finite_nonneg(self.viewport_height, 0.0);
        let safe_right = finite_nonneg(self.safe_right, 0.0);
        let safe_bottom = finite_nonneg(self.safe_bottom, 0.0);
        let safe_left = finite_nonneg(self.safe_left, 0.0);
        let keyboard_inset = finite_nonneg(self.keyboard_inset, 0.0);
        let max_height = self.max_sheet_height(config.top_margin);
        let (med_frac, large_frac) = config.sanitized_fractions();
        let medium_height = (viewport_height * med_frac).clamp(0.0, max_height);
        let large_height = (viewport_height * large_frac).clamp(medium_height, max_height);
        let pick = |d: SheetDetent| match d {
            SheetDetent::Medium => medium_height,
            SheetDetent::Large => large_height,
        };
        SheetLayout {
            height: pick(config.clamp_detent(detent)),
            medium_height,
            large_height,
            lowest_height: pick(config.lowest_detent()),
            highest_height: pick(config.highest_detent()),
            max_height,
            bottom_offset: keyboard_inset,
            content_bottom_padding: (safe_bottom - keyboard_inset).max(0.0),
            content_left_padding: safe_left,
            content_right_padding: safe_right,
        }
    }
}

/// Computed resting panel geometry for a bottom sheet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SheetLayout {
    pub height: f32,
    pub medium_height: f32,
    pub large_height: f32,
    pub lowest_height: f32,
    pub highest_height: f32,
    pub max_height: f32,
    pub bottom_offset: f32,
    pub content_bottom_padding: f32,
    pub content_left_padding: f32,
    pub content_right_padding: f32,
}

/// Interaction phase of [`SheetState`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SheetPhase {
    #[default]
    Closed,
    Open,
    Dragging { start_height: f32, drag_dy: f32, velocity_y: f32 },
}

impl SheetPhase {
    pub fn is_closed(self) -> bool { matches!(self, Self::Closed) }
    pub fn is_open(self) -> bool { !self.is_closed() }
    pub fn is_dragging(self) -> bool { matches!(self, Self::Dragging { .. }) }
}

/// Events fed into [`SheetState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SheetEvent {
    Open { detent: Option<SheetDetent> },
    Close,
    SetDetent(SheetDetent),
    DragStart { metrics: SheetMetrics, now: f64 },
    DragMove { dy: f32, metrics: SheetMetrics, now: f64 },
    DragEnd { dy: f32, metrics: SheetMetrics, now: f64 },
    DragCancel,
}

/// Side effects returned by [`SheetState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetEffect {
    Opened(SheetDetent),
    DetentChanged(SheetDetent),
    Snapped(SheetDetent),
    Dismissed,
}

/// App-owned state machine for a bottom sheet with detents and drag-to-dismiss.
#[derive(Clone, Debug, PartialEq)]
pub struct SheetState {
    config: SheetConfig,
    phase: SheetPhase,
    detent: SheetDetent,
    reduced_motion: bool,
    drag_base_dy: f32,
    last_dy: f32,
    last_time: f64,
    last_move_time: f64,
    has_velocity: bool,
    last_release_velocity: f32,
}

impl Default for SheetState {
    fn default() -> Self { Self::new() }
}

impl SheetState {
    /// Creates a closed sheet state with [`SheetConfig::default`] resting at `Medium`.
    pub fn new() -> Self { Self::with_config(SheetConfig::default()) }
    /// Creates a closed sheet state with `config`, initialized to its lowest enabled detent.
    pub fn with_config(config: SheetConfig) -> Self {
        let detent = config.lowest_detent();
        Self {
            config,
            phase: SheetPhase::Closed,
            detent,
            reduced_motion: false,
            drag_base_dy: 0.0,
            last_dy: 0.0,
            last_time: 0.0,
            last_move_time: 0.0,
            has_velocity: false,
            last_release_velocity: 0.0,
        }
    }
    pub fn config(&self) -> &SheetConfig { &self.config }
    pub fn config_mut(&mut self) -> &mut SheetConfig { &mut self.config }
    pub fn set_config(&mut self, config: SheetConfig) {
        self.config = config;
        self.detent = self.config.clamp_detent(self.detent);
    }
    pub fn phase(&self) -> SheetPhase { self.phase }
    pub fn is_open(&self) -> bool { self.phase.is_open() }
    pub fn is_dragging(&self) -> bool { self.phase.is_dragging() }
    pub fn detent(&self) -> SheetDetent { self.config.clamp_detent(self.detent) }
    pub fn reduced_motion(&self) -> bool { self.reduced_motion }
    pub fn set_reduced_motion(&mut self, reduced: bool) { self.reduced_motion = reduced; }
    /// Signed vertical release velocity (pt/s, `> 0` downward) from the last `DragEnd`, or `0.0`.
    #[inline] pub fn last_release_velocity(&self) -> f32 { self.last_release_velocity }

    #[must_use]
    pub fn open(&mut self) -> Effects<SheetEffect> { self.step(SheetEvent::Open { detent: None }) }
    #[must_use]
    pub fn open_at(&mut self, detent: SheetDetent) -> Effects<SheetEffect> {
        self.step(SheetEvent::Open { detent: Some(detent) })
    }
    #[must_use]
    pub fn close(&mut self) -> Effects<SheetEffect> { self.step(SheetEvent::Close) }
    #[must_use]
    pub fn set_detent(&mut self, detent: SheetDetent) -> Effects<SheetEffect> {
        self.step(SheetEvent::SetDetent(detent))
    }
    #[must_use]
    pub fn toggle_detent(&mut self) -> Effects<SheetEffect> {
        if !self.config.has_both_detents() { return Effects::none(); }
        let next = match self.detent() {
            SheetDetent::Medium => SheetDetent::Large,
            SheetDetent::Large => SheetDetent::Medium,
        };
        self.set_detent(next)
    }

    /// Seeds an active drag from the sheet's currently presented vertical offset (relative to its
    /// resting detent, `> 0` downward), so catching a settling sheet holds it in place and applies
    /// subsequent `DragMove` and `DragEnd` deltas from that position without spiking velocity.
    /// No-op when not dragging or when `visual_dy` is non-finite.
    pub fn seed_drag_offset(&mut self, visual_dy: f32) {
        if !visual_dy.is_finite() { return; }
        let SheetPhase::Dragging { start_height, drag_dy, velocity_y } = self.phase else { return };
        let shift = visual_dy - self.drag_base_dy;
        self.drag_base_dy = visual_dy;
        self.last_dy = finite_delta(self.last_dy + shift);
        self.phase = SheetPhase::Dragging {
            start_height,
            drag_dy: finite_delta(drag_dy + shift),
            velocity_y,
        };
    }

    /// Signed visual vertical drag offset (`El::live_offset` Y) relative to resting position
    /// (`> 0` downward, `< 0` upward), with rubber-band resistance past limits.
    pub fn visual_drag_dy(&self, metrics: SheetMetrics) -> f32 {
        let SheetPhase::Dragging { start_height, drag_dy, .. } = self.phase else { return 0.0 };
        let layout = metrics.layout(self.detent(), &self.config);
        let max_up = (layout.highest_height - start_height).max(0.0);
        // Anchor resistance at a caught overshoot so pressing mid-settle never jumps backward.
        let up_anchor = max_up.max(-self.drag_base_dy);
        if drag_dy < -up_anchor {
            let limit = (MAX_RUBBER_BAND - (up_anchor - max_up)).max(0.0);
            return -(up_anchor + rubber_band((-drag_dy) - up_anchor, limit));
        }
        if !self.config.dismissible {
            let max_down = (start_height - layout.lowest_height).max(0.0);
            let down_anchor = max_down.max(self.drag_base_dy);
            if drag_dy > down_anchor {
                let limit = (MAX_RUBBER_BAND - (down_anchor - max_down)).max(0.0);
                return down_anchor + rubber_band(drag_dy - down_anchor, limit);
            }
        }
        drag_dy.min((start_height + layout.bottom_offset).max(self.drag_base_dy))
    }

    /// Normalized backdrop scrim opacity multiplier (`0.0..=1.0`).
    pub fn scrim_opacity(&self, metrics: SheetMetrics) -> f32 {
        match self.phase {
            SheetPhase::Closed => 0.0,
            SheetPhase::Open => 1.0,
            SheetPhase::Dragging { start_height, .. } => {
                let layout = metrics.layout(self.detent(), &self.config);
                if layout.lowest_height <= 0.0 || !self.config.dismissible { return 1.0; }
                let visible = (start_height - self.visual_drag_dy(metrics)).max(0.0);
                (visible / layout.lowest_height).clamp(0.0, 1.0)
            }
        }
    }

    /// Advances the state machine deterministically on `event`.
    #[must_use]
    pub fn step(&mut self, event: SheetEvent) -> Effects<SheetEffect> {
        match event {
            SheetEvent::Open { detent } => {
                let target = self.config.clamp_detent(detent.unwrap_or(self.detent));
                let (was_open, prev) = (self.is_open(), self.detent);
                self.detent = target;
                self.phase = SheetPhase::Open;
                self.reset_velocity();
                if !was_open {
                    Effects::one(SheetEffect::Opened(target))
                } else if prev != target {
                    Effects::one(SheetEffect::DetentChanged(target))
                } else {
                    Effects::none()
                }
            }
            SheetEvent::Close => {
                self.reset_velocity();
                if self.phase.is_open() {
                    self.phase = SheetPhase::Closed;
                    Effects::one(SheetEffect::Dismissed)
                } else {
                    Effects::none()
                }
            }
            SheetEvent::SetDetent(detent) => {
                let target = self.config.clamp_detent(detent);
                let prev = self.detent;
                self.detent = target;
                if matches!(self.phase, SheetPhase::Dragging { .. }) {
                    self.phase = SheetPhase::Open;
                    self.reset_velocity();
                }
                if self.phase.is_open() && prev != target {
                    Effects::one(SheetEffect::DetentChanged(target))
                } else {
                    Effects::none()
                }
            }
            SheetEvent::DragStart { metrics, now } => {
                if !self.phase.is_open() { return Effects::none(); }
                let t = finite_time(now);
                let start_height = metrics.layout(self.detent(), &self.config).height;
                self.phase = SheetPhase::Dragging { start_height, drag_dy: 0.0, velocity_y: 0.0 };
                self.drag_base_dy = 0.0;
                self.last_dy = 0.0;
                self.last_time = t;
                self.last_move_time = t;
                self.has_velocity = false;
                self.last_release_velocity = 0.0;
                Effects::none()
            }
            SheetEvent::DragMove { dy, now, .. } => {
                let SheetPhase::Dragging { start_height, velocity_y, .. } = self.phase else {
                    return Effects::none();
                };
                let (dy, t) = (finite_delta(self.drag_base_dy + finite_delta(dy)), finite_time(now));
                let next_v = self.record_velocity(dy, t, velocity_y);
                self.phase = SheetPhase::Dragging { start_height, drag_dy: dy, velocity_y: next_v };
                Effects::none()
            }
            SheetEvent::DragEnd { dy, metrics, now } => {
                let SheetPhase::Dragging { start_height, velocity_y, .. } = self.phase else {
                    return Effects::none();
                };
                let (dy, t) = (finite_delta(self.drag_base_dy + finite_delta(dy)), finite_time(now));
                let next_v = self.record_velocity(dy, t, velocity_y);
                let fresh_v = if self.has_velocity && (t - self.last_move_time) <= STALE_VELOCITY_DT {
                    next_v
                } else {
                    0.0
                };
                self.reset_velocity();
                self.last_release_velocity = if fresh_v.is_finite() { fresh_v } else { 0.0 };
                self.resolve_release(start_height, dy, fresh_v, metrics)
            }
            SheetEvent::DragCancel => {
                if matches!(self.phase, SheetPhase::Dragging { .. }) {
                    self.phase = SheetPhase::Open;
                    self.reset_velocity();
                    Effects::one(SheetEffect::Snapped(self.detent()))
                } else {
                    Effects::none()
                }
            }
        }
    }

    fn reset_velocity(&mut self) {
        self.drag_base_dy = 0.0;
        self.last_dy = 0.0;
        self.last_time = 0.0;
        self.last_move_time = 0.0;
        self.has_velocity = false;
        self.last_release_velocity = 0.0;
    }

    fn record_velocity(&mut self, dy: f32, now: f64, prev_v: f32) -> f32 {
        let (dt, delta) = (now - self.last_time, dy - self.last_dy);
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
            self.last_dy = dy;
            self.last_time = now;
        }
        v
    }

    fn resolve_release(
        &mut self,
        start_height: f32,
        dy: f32,
        velocity: f32,
        metrics: SheetMetrics,
    ) -> Effects<SheetEffect> {
        let start_detent = self.detent();
        let layout = metrics.layout(start_detent, &self.config);
        let current_h = start_height - dy;
        let low = self.config.lowest_detent();
        let dismiss_cutoff = layout.lowest_height * (1.0 - self.config.dismiss_fraction);
        let upward_flick = velocity <= -self.config.snap_velocity;
        let downward_flick = velocity >= self.config.snap_velocity;
        let dismiss_flick = velocity >= self.config.dismiss_velocity;

        if self.config.dismissible && !upward_flick && dy > 0.0 {
            let past_cutoff = current_h <= dismiss_cutoff;
            let flicked_out = dismiss_flick && (start_detent == low || current_h < layout.lowest_height);
            if past_cutoff || flicked_out {
                self.phase = SheetPhase::Closed;
                return Effects::one(SheetEffect::Dismissed);
            }
        }

        let target = if self.config.has_both_detents() {
            if upward_flick {
                SheetDetent::Large
            } else if downward_flick {
                SheetDetent::Medium
            } else if current_h >= 0.5 * (layout.medium_height + layout.large_height) {
                SheetDetent::Large
            } else {
                SheetDetent::Medium
            }
        } else {
            start_detent
        };

        self.phase = SheetPhase::Open;
        self.detent = target;
        let mut effects = Effects::none();
        if target != start_detent { effects.push(SheetEffect::DetentChanged(target)); }
        effects.push(SheetEffect::Snapped(target));
        effects
    }
}