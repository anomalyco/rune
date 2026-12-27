//! Headless pull-to-refresh state machine and composable scroll-viewport decorator.
//!
//! Only direct user pulls ([`ScrollSource::Direct`]) past the top edge (`offset_y < 0.0`) can arm a
//! refresh; momentum flings, elastic bounce returns, and programmatic offset restores never arm it.
//! After a refresh finishes while the viewport is still pulled past the top, the machine waits in
//! [`PullToRefreshPhase::AwaitingReset`] until `offset_y >= 0.0` so one long pull cannot fire
//! twice.

use std::rc::Rc;

use rune::machine::Effects;
use rune::{El, Haptic, Live, ScrollPos, ScrollSource, Tx};

#[cfg(test)]
#[path = "pull_to_refresh_tests.rs"]
mod tests;

/// Default vertical overscroll pull distance (logical points) required to arm a refresh.
pub const DEFAULT_PULL_THRESHOLD: f32 = 64.0;
/// Default custom accessibility action identifier registered by [`attach_pull_to_refresh`].
pub const DEFAULT_REFRESH_ACTION_ID: &str = "refresh";
/// Default custom accessibility action label registered by [`attach_pull_to_refresh`].
pub const DEFAULT_REFRESH_ACTION_LABEL: &str = "Refresh";

fn sanitize_threshold(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { DEFAULT_PULL_THRESHOLD }
}

fn pull_distance(offset_y: f32) -> f32 {
    if offset_y.is_finite() && offset_y < 0.0 { -offset_y } else { 0.0 }
}

/// Configuration for [`PullToRefreshState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PullToRefreshConfig {
    /// Overscroll pull distance in logical points required to arm a refresh.
    pub threshold: f32,
    /// When `true`, pulls and accessibility triggers are ignored (for example during an initial
    /// load, row swipe, selection mode, or while a drawer owns the gesture).
    pub disabled: bool,
}

impl Default for PullToRefreshConfig {
    fn default() -> Self {
        Self { threshold: DEFAULT_PULL_THRESHOLD, disabled: false }
    }
}

impl PullToRefreshConfig {
    /// Sets the pull threshold in logical points (non-finite or non-positive values fall back to
    /// [`DEFAULT_PULL_THRESHOLD`]).
    pub fn threshold(mut self, threshold: f32) -> Self {
        self.threshold = sanitize_threshold(threshold);
        self
    }

    /// Enables or disables pull-to-refresh.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Explicit phase of [`PullToRefreshState`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PullToRefreshPhase {
    /// At rest and ready to respond to a direct pull past the top edge.
    #[default]
    Idle,
    /// Being pulled directly by the user, still short of [`PullToRefreshConfig::threshold`].
    Pulling { distance: f32 },
    /// Pulled at or past [`PullToRefreshConfig::threshold`]; releasing fires a refresh.
    Armed { distance: f32 },
    /// A refresh is currently in flight until [`PullToRefreshEvent::SetRefreshing`]`(false)`.
    Refreshing,
    /// A refresh ended while still overscrolled; waits for `offset_y >= 0.0` before re-arming.
    AwaitingReset,
}

/// Input events fed into [`PullToRefreshState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PullToRefreshEvent {
    /// Viewport vertical scroll offset and the [`ScrollSource`] that produced it.
    Scroll { offset_y: f32, source: ScrollSource },
    /// Explicit gesture release (also inferred when an armed pull leaves [`ScrollSource::Direct`]).
    Release,
    /// Another gesture (such as a row swipe or drawer) took over; disarm without firing.
    Cancel,
    /// App-owned refreshing flag update.
    SetRefreshing(bool),
    /// Enables or disables arming and triggering.
    SetDisabled(bool),
    /// Explicit refresh request (for example from a screen reader's custom Refresh action).
    Trigger,
}

impl PullToRefreshEvent {
    /// Builds a [`PullToRefreshEvent::Scroll`] from a [`ScrollPos`].
    pub const fn from_scroll_pos(pos: ScrollPos) -> Self {
        Self::Scroll { offset_y: pos.offset[1], source: pos.source }
    }
}

/// Side effects emitted by [`PullToRefreshState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PullToRefreshEffect {
    /// Normalized pull progress in `0.0..=1.0` changed.
    Progress(f32),
    /// The pull just crossed the threshold into [`PullToRefreshPhase::Armed`]; emit a haptic tick.
    ArmedHaptic,
    /// An armed pull moved back above the threshold without releasing.
    Disarmed,
    /// Start the app's refresh operation.
    Refresh,
}

/// Deterministic pull-to-refresh state machine with zero visual chrome.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PullToRefreshState {
    phase: PullToRefreshPhase,
    config: PullToRefreshConfig,
    last_offset_y: f32,
}

impl PullToRefreshState {
    /// Creates a new state machine with `config`.
    pub fn new(mut config: PullToRefreshConfig) -> Self {
        config.threshold = sanitize_threshold(config.threshold);
        Self { phase: PullToRefreshPhase::Idle, config, last_offset_y: 0.0 }
    }

    /// Current phase.
    pub const fn phase(&self) -> PullToRefreshPhase {
        self.phase
    }

    /// Active configuration.
    pub const fn config(&self) -> PullToRefreshConfig {
        self.config
    }

    /// Whether a refresh is currently in flight.
    pub const fn is_refreshing(&self) -> bool {
        matches!(self.phase, PullToRefreshPhase::Refreshing)
    }

    /// Whether releasing now will trigger a refresh.
    pub const fn is_armed(&self) -> bool {
        matches!(self.phase, PullToRefreshPhase::Armed { .. })
    }

    /// Whether pull-to-refresh is currently disabled.
    pub const fn is_disabled(&self) -> bool {
        self.config.disabled
    }

    /// Current overscroll pull distance in logical points (`0.0` outside active pulls).
    pub const fn distance(&self) -> f32 {
        match self.phase {
            PullToRefreshPhase::Pulling { distance } | PullToRefreshPhase::Armed { distance } => {
                distance
            }
            PullToRefreshPhase::Idle
            | PullToRefreshPhase::Refreshing
            | PullToRefreshPhase::AwaitingReset => 0.0,
        }
    }

    /// Unclamped pull progress (`distance / threshold`, or `1.0` while refreshing).
    pub fn raw_progress(&self) -> f32 {
        if self.is_refreshing() {
            return 1.0;
        }
        self.distance() / sanitize_threshold(self.config.threshold)
    }

    /// Clamped pull progress in `0.0..=1.0` (`1.0` while armed or refreshing).
    pub fn progress(&self) -> f32 {
        self.raw_progress().clamp(0.0, 1.0)
    }

    /// Advances the state machine by one `event` and returns the resulting effects.
    pub fn step(&mut self, event: PullToRefreshEvent) -> Effects<PullToRefreshEffect> {
        let prev_progress = self.progress();
        let mut fx = Effects::none();
        let threshold = sanitize_threshold(self.config.threshold);

        match event {
            PullToRefreshEvent::SetDisabled(disabled) => {
                self.config.disabled = disabled;
                if disabled {
                    match self.phase {
                        PullToRefreshPhase::Armed { .. } => {
                            self.phase = PullToRefreshPhase::Idle;
                            fx.push(PullToRefreshEffect::Disarmed);
                        }
                        PullToRefreshPhase::Pulling { .. } => {
                            self.phase = PullToRefreshPhase::Idle;
                        }
                        PullToRefreshPhase::Idle
                        | PullToRefreshPhase::Refreshing
                        | PullToRefreshPhase::AwaitingReset => {}
                    }
                }
            }
            PullToRefreshEvent::SetRefreshing(true) => {
                self.phase = PullToRefreshPhase::Refreshing;
            }
            PullToRefreshEvent::SetRefreshing(false) => {
                if matches!(self.phase, PullToRefreshPhase::Refreshing) {
                    self.phase = if self.last_offset_y < 0.0 {
                        PullToRefreshPhase::AwaitingReset
                    } else {
                        PullToRefreshPhase::Idle
                    };
                }
            }
            PullToRefreshEvent::Cancel => match self.phase {
                PullToRefreshPhase::Armed { .. } => {
                    self.phase = if self.last_offset_y < 0.0 {
                        PullToRefreshPhase::AwaitingReset
                    } else {
                        PullToRefreshPhase::Idle
                    };
                    fx.push(PullToRefreshEffect::Disarmed);
                }
                PullToRefreshPhase::Pulling { .. } => {
                    self.phase = PullToRefreshPhase::Idle;
                }
                PullToRefreshPhase::Idle
                | PullToRefreshPhase::Refreshing
                | PullToRefreshPhase::AwaitingReset => {}
            },
            PullToRefreshEvent::Release => {
                self.handle_release(&mut fx);
            }
            PullToRefreshEvent::Trigger => {
                if !self.config.disabled && !self.is_refreshing() {
                    self.phase = PullToRefreshPhase::Refreshing;
                    fx.push(PullToRefreshEffect::Refresh);
                }
            }
            PullToRefreshEvent::Scroll { offset_y, source } => {
                if offset_y.is_finite() {
                    self.last_offset_y = offset_y;
                }
                let dist = pull_distance(offset_y);
                match self.phase {
                    PullToRefreshPhase::Refreshing => {}
                    PullToRefreshPhase::AwaitingReset => {
                        if dist == 0.0 {
                            self.phase = PullToRefreshPhase::Idle;
                        }
                    }
                    PullToRefreshPhase::Idle | PullToRefreshPhase::Pulling { .. } => {
                        if !self.config.disabled && source == ScrollSource::Direct && dist > 0.0 {
                            if dist >= threshold {
                                self.phase = PullToRefreshPhase::Armed { distance: dist };
                                fx.push(PullToRefreshEffect::ArmedHaptic);
                            } else {
                                self.phase = PullToRefreshPhase::Pulling { distance: dist };
                            }
                        } else if matches!(self.phase, PullToRefreshPhase::Pulling { .. }) {
                            self.phase = PullToRefreshPhase::Idle;
                        }
                    }
                    PullToRefreshPhase::Armed { .. } => match source {
                        ScrollSource::Direct if !self.config.disabled => {
                            if dist >= threshold {
                                self.phase = PullToRefreshPhase::Armed { distance: dist };
                            } else {
                                self.phase = if dist > 0.0 {
                                    PullToRefreshPhase::Pulling { distance: dist }
                                } else {
                                    PullToRefreshPhase::Idle
                                };
                                fx.push(PullToRefreshEffect::Disarmed);
                            }
                        }
                        ScrollSource::Programmatic => {
                            self.phase = PullToRefreshPhase::Idle;
                            fx.push(PullToRefreshEffect::Disarmed);
                        }
                        _ => {
                            self.handle_release(&mut fx);
                        }
                    },
                }
            }
        }

        let next_progress = self.progress();
        if (next_progress - prev_progress).abs() > f32::EPSILON {
            fx.push(PullToRefreshEffect::Progress(next_progress));
        }
        fx
    }

    fn handle_release(&mut self, fx: &mut Effects<PullToRefreshEffect>) {
        match self.phase {
            PullToRefreshPhase::Armed { .. } if !self.config.disabled => {
                self.phase = PullToRefreshPhase::Refreshing;
                fx.push(PullToRefreshEffect::Refresh);
            }
            PullToRefreshPhase::Armed { .. } => {
                self.phase = PullToRefreshPhase::Idle;
                fx.push(PullToRefreshEffect::Disarmed);
            }
            PullToRefreshPhase::Pulling { .. } => {
                self.phase = PullToRefreshPhase::Idle;
            }
            PullToRefreshPhase::Idle
            | PullToRefreshPhase::Refreshing
            | PullToRefreshPhase::AwaitingReset => {}
        }
    }
}

/// Decorates a scroll viewport with pull-to-refresh handling, keeping any previously attached
/// stateful scroll-offset handler via [`El::chain_scroll_offset_state`].
///
/// Enables [`El::always_bounce_y`] and registers a custom accessibility action
/// ([`DEFAULT_REFRESH_ACTION_ID`]) when `disabled` is `false`. Emits [`Haptic::Selection`] when
/// the pull arms, and writes normalized `0.0..=1.0` progress into `progress` when provided.
pub fn attach_pull_to_refresh<S: 'static>(
    viewport: El,
    progress: Option<Live<f32>>,
    disabled: bool,
    action_label: impl Into<String>,
    state_of: fn(&mut S) -> &mut PullToRefreshState,
    on_refresh: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let on_refresh = Rc::new(on_refresh);
    let scroll_refresh = Rc::clone(&on_refresh);
    let scroll_progress = progress.clone();
    let mut el = viewport
        .always_bounce_y(!disabled)
        .chain_scroll_offset_state(move |s: &mut S, pos: ScrollPos, tx: &mut Tx| {
            let st = state_of(s);
            if st.is_disabled() != disabled {
                let _ = st.step(PullToRefreshEvent::SetDisabled(disabled));
            }
            let before_kind = std::mem::discriminant(&st.phase());
            let fx = st.step(PullToRefreshEvent::from_scroll_pos(pos));
            let after_kind = std::mem::discriminant(&st.phase());
            let mut fired = false;
            let mut progress_changed = false;
            for eff in fx {
                match eff {
                    PullToRefreshEffect::Progress(p) => {
                        progress_changed = true;
                        if let Some(live) = &scroll_progress {
                            live.set(p);
                        }
                    }
                    PullToRefreshEffect::ArmedHaptic => tx.haptic(Haptic::Selection),
                    PullToRefreshEffect::Disarmed => {}
                    PullToRefreshEffect::Refresh => fired = true,
                }
            }
            if fired {
                scroll_refresh(s, tx);
            } else if before_kind == after_kind
                && (scroll_progress.is_some() || !progress_changed)
            {
                tx.live_only();
            }
        });

    if !disabled {
        let label = action_label.into();
        el = el.a11y_action(DEFAULT_REFRESH_ACTION_ID, label, move |s: &mut S, tx: &mut Tx| {
            let fx = state_of(s).step(PullToRefreshEvent::Trigger);
            let mut fired = false;
            for eff in fx {
                match eff {
                    PullToRefreshEffect::Progress(p) => {
                        if let Some(live) = &progress {
                            live.set(p);
                        }
                    }
                    PullToRefreshEffect::Refresh => fired = true,
                    PullToRefreshEffect::ArmedHaptic | PullToRefreshEffect::Disarmed => {}
                }
            }
            if fired {
                on_refresh(s, tx);
            } else {
                tx.live_only();
            }
        });
    }
    el
}
