//! Headless scroll-aware (hide-on-scroll / "enter always") app bar state machine and wiring helpers.
//!
//! Tracks direct and momentum scroll travel continuously 1:1 across `collapsible_height` after
//! directional hysteresis thresholds, snaps to fully shown (`0.0`) or fully collapsed (`1.0`) on
//! [`AppBarEvent::Settle`], and moves only the baseline on programmatic restores, elastic bounce
//! returns, and `ScrollSource::None` so navigation keeps the bar's state.
//!
//! The bar stays shown whenever a descendant holds focus ([`AppBarEvent::FocusWithin`]) or the
//! caller sets `keep_shown` ([`AppBarEvent::SetKeepShown`], for example tied to native assistive
//! technology while keeping browsers responsive).

use rune::machine::Effects;
use rune::{El, Live, ScrollPos, ScrollSource, Tx};

#[cfg(test)]
#[path = "app_bar_tests.rs"]
mod tests;

/// Default collapsible header height in logical points.
pub const DEFAULT_APP_BAR_HEIGHT: f32 = 56.0;
/// Default downward travel (logical points) before collapsing begins.
pub const DEFAULT_HIDE_THRESHOLD: f32 = 8.0;
/// Default upward travel (logical points) before revealing begins.
pub const DEFAULT_SHOW_THRESHOLD: f32 = 4.0;
/// Default collapse fraction at or above which [`AppBarEvent::Settle`] snaps to `1.0`.
pub const DEFAULT_SNAP_THRESHOLD: f32 = 0.5;

fn finite_nonneg(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { fallback }
}

/// How an [`AppBarState`] responds to vertical scrolling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AppBarMode {
    /// Always fully visible (`collapse_fraction() == 0.0`).
    Pinned,
    /// Collapses on downward travel and returns as soon as the user scrolls back up past
    /// [`AppBarConfig::show_threshold`].
    #[default]
    EnterAlways,
    /// Collapses the primary `collapsible_height` while keeping a secondary `pinned_height` row
    /// (such as tabs) visible.
    CollapseToPinnedRow,
}

/// Configuration for [`AppBarState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppBarConfig {
    /// Scroll response mode.
    pub mode: AppBarMode,
    /// Height in logical points of the collapsible portion of the bar.
    pub collapsible_height: f32,
    /// Height in logical points of the secondary row that stays pinned in
    /// [`AppBarMode::CollapseToPinnedRow`].
    pub pinned_height: f32,
    /// Downward travel hysteresis (logical points) before the bar starts collapsing.
    pub hide_threshold: f32,
    /// Upward travel hysteresis (logical points) before the bar starts revealing.
    pub show_threshold: f32,
    /// Collapse fraction (`0.0..=1.0`) at or above which [`AppBarEvent::Settle`] snaps hidden.
    pub snap_threshold: f32,
}

impl Default for AppBarConfig {
    fn default() -> Self {
        Self {
            mode: AppBarMode::EnterAlways,
            collapsible_height: DEFAULT_APP_BAR_HEIGHT,
            pinned_height: 0.0,
            hide_threshold: DEFAULT_HIDE_THRESHOLD,
            show_threshold: DEFAULT_SHOW_THRESHOLD,
            snap_threshold: DEFAULT_SNAP_THRESHOLD,
        }
    }
}

impl AppBarConfig {
    /// Sets the scroll response mode.
    pub fn mode(mut self, mode: AppBarMode) -> Self {
        self.mode = mode;
        self
    }

    /// Sets the collapsible height in logical points.
    pub fn collapsible_height(mut self, height: f32) -> Self {
        self.collapsible_height = finite_nonneg(height, DEFAULT_APP_BAR_HEIGHT);
        self
    }

    /// Sets the pinned secondary row height in logical points.
    pub fn pinned_height(mut self, height: f32) -> Self {
        self.pinned_height = finite_nonneg(height, 0.0);
        self
    }

    /// Sets downward hysteresis in logical points.
    pub fn hide_threshold(mut self, threshold: f32) -> Self {
        self.hide_threshold = finite_nonneg(threshold, DEFAULT_HIDE_THRESHOLD);
        self
    }

    /// Sets upward hysteresis in logical points.
    pub fn show_threshold(mut self, threshold: f32) -> Self {
        self.show_threshold = finite_nonneg(threshold, DEFAULT_SHOW_THRESHOLD);
        self
    }

    /// Sets the snap threshold fraction in `0.0..=1.0`.
    pub fn snap_threshold(mut self, fraction: f32) -> Self {
        self.snap_threshold =
            if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { DEFAULT_SNAP_THRESHOLD };
        self
    }
}

/// Input events fed into [`AppBarState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AppBarEvent {
    /// Viewport vertical scroll position and source.
    Scroll { offset_y: f32, max_y: f32, source: ScrollSource },
    /// Finger lifted or fling ended: snap to `0.0` (shown) or `1.0` (collapsed).
    Settle,
    /// Whether keyboard/input focus is currently inside the app bar.
    FocusWithin(bool),
    /// Explicit caller override to keep the bar fully shown (for example while a native screen
    /// reader is active).
    SetKeepShown(bool),
    /// Changes the active [`AppBarMode`].
    SetMode(AppBarMode),
}

impl AppBarEvent {
    /// Builds an [`AppBarEvent::Scroll`] from a [`ScrollPos`].
    pub const fn from_scroll_pos(pos: ScrollPos) -> Self {
        Self::Scroll { offset_y: pos.offset[1], max_y: pos.max[1], source: pos.source }
    }
}

/// Side effects emitted by [`AppBarState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AppBarEffect {
    /// Effective collapse fraction (`0.0` = shown, `1.0` = collapsed) changed.
    CollapseChanged(f32),
    /// [`AppBarEvent::Settle`] chose a snap target (`0.0` or `1.0`).
    SnapTo(f32),
}

/// Deterministic scroll-aware app bar state machine with zero visual chrome.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AppBarState {
    config: AppBarConfig,
    collapsed_px: f32,
    last_offset_y: Option<f32>,
    pending_delta: f32,
    focus_within: bool,
    keep_shown: bool,
}

impl AppBarState {
    /// Creates a new app bar state machine with `config`.
    pub fn new(config: AppBarConfig) -> Self {
        let config = AppBarConfig::default()
            .mode(config.mode)
            .collapsible_height(config.collapsible_height)
            .pinned_height(config.pinned_height)
            .hide_threshold(config.hide_threshold)
            .show_threshold(config.show_threshold)
            .snap_threshold(config.snap_threshold);
        Self { config, ..Self::default() }
    }

    /// Active configuration.
    pub const fn config(&self) -> AppBarConfig {
        self.config
    }

    /// Whether the bar is currently forced open by mode, focus-within, or `keep_shown`.
    pub const fn is_forced_shown(&self) -> bool {
        matches!(self.config.mode, AppBarMode::Pinned) || self.focus_within || self.keep_shown
    }

    /// Effective collapse fraction in `0.0..=1.0` (`0.0` = fully shown, `1.0` = fully collapsed).
    pub fn collapse_fraction(&self) -> f32 {
        if self.is_forced_shown() || self.config.collapsible_height <= 0.0 {
            return 0.0;
        }
        (self.collapsed_px / self.config.collapsible_height).clamp(0.0, 1.0)
    }

    /// Vertical translation (in `-collapsible_height..=0.0`) to apply to the bar.
    pub fn offset_y(&self) -> f32 {
        -self.collapse_fraction() * self.config.collapsible_height
    }

    /// Total currently visible bar height in logical points (including `pinned_height`).
    pub fn visible_height(&self) -> f32 {
        let pinned = match self.config.mode {
            AppBarMode::CollapseToPinnedRow | AppBarMode::Pinned => self.config.pinned_height,
            AppBarMode::EnterAlways => 0.0,
        };
        pinned + (1.0 - self.collapse_fraction()) * self.config.collapsible_height
    }

    /// Advances the state machine by one `event` and returns the resulting effects.
    pub fn step(&mut self, event: AppBarEvent) -> Effects<AppBarEffect> {
        let prev = self.collapse_fraction();
        let mut fx = Effects::none();
        let h = self.config.collapsible_height;

        match event {
            AppBarEvent::FocusWithin(within) => {
                self.focus_within = within;
                if within {
                    self.collapsed_px = 0.0;
                    self.pending_delta = 0.0;
                }
            }
            AppBarEvent::SetKeepShown(keep) => {
                self.keep_shown = keep;
                if keep {
                    self.collapsed_px = 0.0;
                    self.pending_delta = 0.0;
                }
            }
            AppBarEvent::SetMode(mode) => {
                self.config.mode = mode;
                if matches!(mode, AppBarMode::Pinned) {
                    self.collapsed_px = 0.0;
                    self.pending_delta = 0.0;
                }
            }
            AppBarEvent::Settle => {
                self.pending_delta = 0.0;
                if !self.is_forced_shown() && h > 0.0 {
                    let frac = self.collapse_fraction();
                    let at_top = self.last_offset_y.unwrap_or(0.0) < h;
                    let target = if !at_top && frac >= self.config.snap_threshold { 1.0 } else { 0.0 };
                    self.collapsed_px = target * h;
                    if (target - frac).abs() > f32::EPSILON {
                        fx.push(AppBarEffect::SnapTo(target));
                    }
                }
            }
            AppBarEvent::Scroll { offset_y, max_y, source } => {
                if !offset_y.is_finite() {
                    return fx;
                }
                let max_clamped = if max_y.is_finite() { max_y.max(0.0) } else { f32::INFINITY };
                let clamped_y = offset_y.clamp(0.0, max_clamped);
                let Some(prev_y) = self.last_offset_y.replace(clamped_y) else {
                    return fx;
                };
                if !matches!(source, ScrollSource::Direct | ScrollSource::Momentum) {
                    // Programmatic restores, bounce returns, and layout-only ticks only move the
                    // baseline so the bar keeps its state across navigation.
                    self.pending_delta = 0.0;
                    return fx;
                }
                if self.is_forced_shown() || h <= 0.0 {
                    self.pending_delta = 0.0;
                    return fx;
                }
                let dy = clamped_y - prev_y;
                if dy == 0.0 {
                    return fx;
                }
                if (dy > 0.0 && self.pending_delta < 0.0) || (dy < 0.0 && self.pending_delta > 0.0) {
                    self.pending_delta = 0.0;
                }
                let threshold = if dy > 0.0 {
                    self.config.hide_threshold
                } else {
                    self.config.show_threshold
                };
                let already_moving = (dy > 0.0 && self.collapsed_px > 0.0 && self.pending_delta >= threshold)
                    || (dy < 0.0 && self.collapsed_px < h && -self.pending_delta >= threshold);
                let applied = if already_moving {
                    dy
                } else {
                    let prev_pending = self.pending_delta;
                    self.pending_delta += dy;
                    if self.pending_delta.abs() >= threshold {
                        let excess = self.pending_delta.abs() - threshold.max(prev_pending.abs());
                        excess.copysign(dy)
                    } else {
                        0.0
                    }
                };
                if applied != 0.0 {
                    // Never collapse further than the current scroll offset from the top.
                    let ceiling = h.min(clamped_y);
                    self.collapsed_px = (self.collapsed_px + applied).clamp(0.0, ceiling);
                } else if clamped_y < self.collapsed_px {
                    self.collapsed_px = clamped_y;
                }
            }
        }

        let next = self.collapse_fraction();
        if (next - prev).abs() > f32::EPSILON {
            fx.push(AppBarEffect::CollapseChanged(next));
        }
        fx
    }
}

/// Attaches an [`AppBarState`] to a scroll viewport via [`El::chain_scroll_offset_state`], so it
/// composes with pull-to-refresh or other scroll observers on the same viewport.
///
/// When `collapse` is `Some`, writes the `0.0..=1.0` collapse fraction into the [`Live`] handle
/// and calls [`Tx::live_only`] so scrolling avoids view rebuilds.
pub fn attach_app_bar_scroll<S: 'static>(
    viewport: El,
    collapse: Option<Live<f32>>,
    state_of: fn(&mut S) -> &mut AppBarState,
) -> El {
    viewport.chain_scroll_offset_state(move |s: &mut S, pos: ScrollPos, tx: &mut Tx| {
        let fx = state_of(s).step(AppBarEvent::from_scroll_pos(pos));
        let mut changed = false;
        for eff in fx {
            if let AppBarEffect::CollapseChanged(frac) = eff {
                changed = true;
                if let Some(live) = &collapse {
                    live.set(frac);
                }
            }
        }
        if collapse.is_some() || !changed {
            tx.live_only();
        }
    })
}

/// Pins an app bar header with [`El::sticky_top`] and keeps it shown automatically while any
/// descendant holds focus via [`El::on_focus_within_change`].
pub fn attach_app_bar_header<S: 'static>(
    header: El,
    sticky_inset: f32,
    state_of: fn(&mut S) -> &mut AppBarState,
) -> El {
    header
        .sticky_top(sticky_inset)
        .on_focus_within_change(move |s: &mut S, within: bool, tx: &mut Tx| {
            let fx = state_of(s).step(AppBarEvent::FocusWithin(within));
            if fx.into_iter().next().is_none() {
                tx.live_only();
            }
        })
}
