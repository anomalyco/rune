//! Headless side slide-over drawer state machine (`SwipeEdge::Left` / `SwipeEdge::Right`).
//!
//! Supports interactive live swipe-to-open from closed, live swipe-to-dismiss while open,
//! rubber-band overscroll past the fully-open edge, [`VelocityTracker`]-backed release velocity,
//! and [`fling_commits`] commit/cancel decisions with zero wall-clock calls or design tokens.

use rune::machine::Effects;
use rune::{FlingRule, SwipeEdge, VelocityTracker, fling_commits, rubber_band};

/// Default preferred drawer width in logical points.
pub const DEFAULT_DRAWER_WIDTH: f32 = 300.0;
/// Default maximum fraction of viewport width occupied by a drawer.
pub const DEFAULT_DRAWER_MAX_FRACTION: f32 = 0.85;
/// Default edge-swipe hit zone width in logical points.
pub const DEFAULT_DRAWER_EDGE_WIDTH: f32 = 24.0;
/// Default release velocity threshold (pt/s) for flick open/dismiss.
pub const DEFAULT_DRAWER_VELOCITY: f32 = 500.0;
/// Default travel fraction (`0.0..=1.0`) for slow-drag open/dismiss.
pub const DEFAULT_DRAWER_FRACTION: f32 = 0.35;
/// Default minimum travel (pt) required before a flick commits.
pub const DEFAULT_DRAWER_MIN_FLICK_DISTANCE: f32 = 24.0;

const MAX_RUBBER_BAND: f32 = 56.0;

/// Standard drawer panel sub-element key: `{key}-drawer`.
pub fn drawer_key(key: &str) -> String {
    [key, "-drawer"].concat()
}
/// Standard drawer layer container sub-element key: `{key}-drawer-layer`.
pub fn drawer_layer_key(key: &str) -> String {
    [key, "-drawer-layer"].concat()
}
/// Standard optional pointer edge-drag strip key: `{key}-drawer-edge`.
pub fn drawer_edge_strip_key(key: &str) -> String {
    [key, "-drawer-edge"].concat()
}

fn finite_pos(v: f32, fallback: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        fallback
    }
}
fn finite_clamp(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Configuration for [`DrawerState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawerConfig {
    /// Window edge the drawer slides in from (`Left` or `Right`; `Top`/`Bottom` normalize to `Left`).
    pub edge: SwipeEdge,
    /// Preferred panel width in logical points (default `300.0`).
    pub width: f32,
    /// Maximum fraction of viewport width (`0.1..=1.0`, default `0.85`).
    pub max_fraction: f32,
    /// Touch/pointer edge-swipe zone width in logical points (default `24.0`).
    pub edge_width: f32,
    /// Whether the user can dismiss the drawer by dragging or pressing outside/Escape.
    pub dismissible: bool,
    /// Flick and travel thresholds governing open/dismiss release decisions.
    pub fling: FlingRule,
}

impl Default for DrawerConfig {
    fn default() -> Self {
        Self {
            edge: SwipeEdge::Left,
            width: DEFAULT_DRAWER_WIDTH,
            max_fraction: DEFAULT_DRAWER_MAX_FRACTION,
            edge_width: DEFAULT_DRAWER_EDGE_WIDTH,
            dismissible: true,
            fling: FlingRule::new(
                DEFAULT_DRAWER_MIN_FLICK_DISTANCE,
                DEFAULT_DRAWER_VELOCITY,
                DEFAULT_DRAWER_FRACTION,
            ),
        }
    }
}

impl DrawerConfig {
    /// Returns the horizontal [`SwipeEdge`] (`Right` if configured as `Right`, otherwise `Left`).
    #[inline]
    #[must_use]
    pub const fn effective_edge(self) -> SwipeEdge {
        match self.edge {
            SwipeEdge::Right => SwipeEdge::Right,
            SwipeEdge::Left | SwipeEdge::Top | SwipeEdge::Bottom => SwipeEdge::Left,
        }
    }

    /// Sign mapping inward (toward-open) horizontal travel to window-space X (`+1.0` for `Left`,
    /// `-1.0` for `Right`).
    #[inline]
    #[must_use]
    pub const fn open_sign(self) -> f32 {
        match self.effective_edge() {
            SwipeEdge::Right => -1.0,
            SwipeEdge::Left | SwipeEdge::Top | SwipeEdge::Bottom => 1.0,
        }
    }

    /// Resolved panel width clamped to `viewport_width * max_fraction`.
    #[must_use]
    pub fn panel_width(self, viewport_width: f32) -> f32 {
        let w = finite_pos(self.width, DEFAULT_DRAWER_WIDTH);
        if viewport_width.is_finite() && viewport_width > 0.0 {
            let cap = viewport_width
                * finite_clamp(self.max_fraction, 0.1, 1.0, DEFAULT_DRAWER_MAX_FRACTION);
            w.min(cap).max(0.0)
        } else {
            w
        }
    }

    /// Sanitized edge-swipe width in logical points.
    #[must_use]
    pub fn sanitized_edge_width(self) -> f32 {
        finite_pos(self.edge_width, DEFAULT_DRAWER_EDGE_WIDTH)
    }
}

/// Interaction phase of [`DrawerState`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DrawerPhase {
    #[default]
    Closed,
    Open,
    /// Interactively dragging the drawer open from the closed edge (`drag_dx` in window-space X).
    DraggingOpen {
        drag_dx: f32,
        progress: f32,
    },
    /// Interactively dragging an open drawer toward its closed edge (`drag_dx` in window-space X).
    DraggingClose {
        drag_dx: f32,
        progress: f32,
    },
}

impl DrawerPhase {
    #[inline]
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Closed)
    }
    /// True when the drawer is logically open (`Open` or `DraggingClose`).
    #[inline]
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open | Self::DraggingClose { .. })
    }
    /// True when the drawer should be mounted (`Open`, `DraggingOpen`, or `DraggingClose`).
    #[inline]
    pub fn is_visible(self) -> bool {
        !self.is_closed()
    }
    #[inline]
    pub fn is_dragging(self) -> bool {
        matches!(self, Self::DraggingOpen { .. } | Self::DraggingClose { .. })
    }
}

/// Events fed into [`DrawerState::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DrawerEvent {
    Open,
    Close,
    Toggle,
    DragStart {
        opening: bool,
        now: f64,
    },
    DragMove {
        dx: f32,
        panel_width: f32,
        now: f64,
    },
    DragEnd {
        dx: f32,
        panel_width: f32,
        now: f64,
        velocity_x: Option<f32>,
    },
    DragCancel,
}

/// Side effects emitted by [`DrawerState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawerEffect {
    Opened,
    Dismissed,
    SnappedOpen,
    SnappedClosed,
}

/// App-owned state machine for a slide-over side drawer.
#[derive(Clone, Debug)]
pub struct DrawerState {
    config: DrawerConfig,
    phase: DrawerPhase,
    reduced_motion: bool,
    tracker: VelocityTracker<f32>,
    last_release_velocity: f32,
}

impl Default for DrawerState {
    fn default() -> Self {
        Self::new()
    }
}

impl DrawerState {
    pub fn new() -> Self {
        Self::with_config(DrawerConfig::default())
    }

    pub fn with_config(config: DrawerConfig) -> Self {
        Self {
            config,
            phase: DrawerPhase::Closed,
            reduced_motion: false,
            tracker: VelocityTracker::new(),
            last_release_velocity: 0.0,
        }
    }

    pub fn config(&self) -> &DrawerConfig {
        &self.config
    }
    pub fn set_config(&mut self, config: DrawerConfig) {
        self.config = config;
    }
    pub fn phase(&self) -> DrawerPhase {
        self.phase
    }
    pub fn is_open(&self) -> bool {
        self.phase.is_open()
    }
    pub fn is_visible(&self) -> bool {
        self.phase.is_visible()
    }
    pub fn is_dragging(&self) -> bool {
        self.phase.is_dragging()
    }
    pub fn reduced_motion(&self) -> bool {
        self.reduced_motion
    }
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
    }
    /// Signed window-space horizontal release velocity (pt/s) from the last `DragEnd`, or `0.0`.
    #[inline]
    pub fn last_release_velocity(&self) -> f32 {
        self.last_release_velocity
    }

    #[must_use]
    pub fn open(&mut self) -> Effects<DrawerEffect> {
        self.step(DrawerEvent::Open)
    }
    #[must_use]
    pub fn close(&mut self) -> Effects<DrawerEffect> {
        self.step(DrawerEvent::Close)
    }
    #[must_use]
    pub fn toggle(&mut self) -> Effects<DrawerEffect> {
        self.step(DrawerEvent::Toggle)
    }

    /// Resting window-space X offset when closed (`-w` for `Left`, `+w` for `Right`).
    #[must_use]
    pub fn closed_offset_x(&self, panel_width: f32) -> f32 {
        -self.config.open_sign() * finite_or_zero(panel_width).max(0.0)
    }

    /// Visual window-space X offset relative to the open resting position (`0.0`), with
    /// rubber-band resistance past the fully-open edge and clamped at the closed edge.
    #[must_use]
    pub fn visual_offset_x(&self, panel_width: f32) -> f32 {
        let w = finite_or_zero(panel_width).max(0.0);
        let sign = self.config.open_sign();
        match self.phase {
            DrawerPhase::Closed => -sign * w,
            DrawerPhase::Open => 0.0,
            DrawerPhase::DraggingOpen { drag_dx, .. } => {
                let inward = drag_dx * sign;
                let clamped = if inward <= 0.0 {
                    0.0
                } else if inward <= w {
                    inward
                } else {
                    w + rubber_band(inward - w, MAX_RUBBER_BAND)
                };
                (clamped - w) * sign
            }
            DrawerPhase::DraggingClose { drag_dx, .. } => {
                let inward = drag_dx * sign;
                if inward >= 0.0 {
                    rubber_band(inward, MAX_RUBBER_BAND) * sign
                } else if !self.config.dismissible {
                    -rubber_band(-inward, MAX_RUBBER_BAND) * sign
                } else {
                    inward.max(-w) * sign
                }
            }
        }
    }

    /// Normalized backdrop scrim opacity multiplier (`0.0..=1.0`).
    #[must_use]
    pub fn scrim_opacity(&self) -> f32 {
        match self.phase {
            DrawerPhase::Closed => 0.0,
            DrawerPhase::Open => 1.0,
            DrawerPhase::DraggingOpen { progress, .. }
            | DrawerPhase::DraggingClose { progress, .. } => progress.clamp(0.0, 1.0),
        }
    }

    /// Advances the drawer state machine deterministically on `event`.
    #[must_use]
    pub fn step(&mut self, event: DrawerEvent) -> Effects<DrawerEffect> {
        match event {
            DrawerEvent::Open => {
                self.tracker.reset();
                self.last_release_velocity = 0.0;
                if self.phase.is_open() {
                    self.phase = DrawerPhase::Open;
                    Effects::none()
                } else {
                    self.phase = DrawerPhase::Open;
                    Effects::one(DrawerEffect::Opened)
                }
            }
            DrawerEvent::Close => {
                self.tracker.reset();
                self.last_release_velocity = 0.0;
                if self.phase.is_open() {
                    self.phase = DrawerPhase::Closed;
                    Effects::one(DrawerEffect::Dismissed)
                } else {
                    self.phase = DrawerPhase::Closed;
                    Effects::none()
                }
            }
            DrawerEvent::Toggle => {
                if self.phase.is_open() {
                    self.step(DrawerEvent::Close)
                } else {
                    self.step(DrawerEvent::Open)
                }
            }
            DrawerEvent::DragStart { opening, now } => {
                self.tracker.reset();
                self.last_release_velocity = 0.0;
                if opening {
                    if !self.phase.is_closed() {
                        return Effects::none();
                    }
                    self.tracker.add(now, 0.0);
                    self.phase = DrawerPhase::DraggingOpen {
                        drag_dx: 0.0,
                        progress: 0.0,
                    };
                } else {
                    if !self.phase.is_open() {
                        return Effects::none();
                    }
                    self.tracker.add(now, 0.0);
                    self.phase = DrawerPhase::DraggingClose {
                        drag_dx: 0.0,
                        progress: 1.0,
                    };
                }
                Effects::none()
            }
            DrawerEvent::DragMove {
                dx,
                panel_width,
                now,
            } => {
                let dx = finite_or_zero(dx);
                let w = finite_or_zero(panel_width).max(1.0);
                let sign = self.config.open_sign();
                match self.phase {
                    DrawerPhase::DraggingOpen { .. } => {
                        self.tracker.add(now, dx);
                        let progress = ((dx * sign) / w).clamp(0.0, 1.0);
                        self.phase = DrawerPhase::DraggingOpen {
                            drag_dx: dx,
                            progress,
                        };
                    }
                    DrawerPhase::DraggingClose { .. } => {
                        self.tracker.add(now, dx);
                        let progress = if self.config.dismissible {
                            (1.0 + (dx * sign) / w).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        self.phase = DrawerPhase::DraggingClose {
                            drag_dx: dx,
                            progress,
                        };
                    }
                    DrawerPhase::Closed | DrawerPhase::Open => {}
                }
                Effects::none()
            }
            DrawerEvent::DragEnd {
                dx,
                panel_width,
                now,
                velocity_x,
            } => {
                let dx = finite_or_zero(dx);
                let w = finite_or_zero(panel_width).max(1.0);
                let sign = self.config.open_sign();
                let phase = self.phase;
                if !phase.is_dragging() {
                    return Effects::none();
                }
                self.tracker.add(now, dx);
                let vx = velocity_x
                    .filter(|v| v.is_finite())
                    .unwrap_or_else(|| finite_or_zero(self.tracker.velocity()));
                self.tracker.reset();
                self.last_release_velocity = vx;
                match phase {
                    DrawerPhase::DraggingOpen { .. } => {
                        let travel = dx * sign;
                        let vel_toward = vx * sign;
                        if fling_commits(travel, vel_toward, w, self.config.fling) {
                            self.phase = DrawerPhase::Open;
                            Effects::one(DrawerEffect::Opened)
                        } else {
                            self.phase = DrawerPhase::Closed;
                            Effects::one(DrawerEffect::SnappedClosed)
                        }
                    }
                    DrawerPhase::DraggingClose { .. } => {
                        let travel = -dx * sign;
                        let vel_toward = -vx * sign;
                        if self.config.dismissible
                            && fling_commits(travel, vel_toward, w, self.config.fling)
                        {
                            self.phase = DrawerPhase::Closed;
                            Effects::one(DrawerEffect::Dismissed)
                        } else {
                            self.phase = DrawerPhase::Open;
                            Effects::one(DrawerEffect::SnappedOpen)
                        }
                    }
                    DrawerPhase::Closed | DrawerPhase::Open => Effects::none(),
                }
            }
            DrawerEvent::DragCancel => {
                self.tracker.reset();
                self.last_release_velocity = 0.0;
                match self.phase {
                    DrawerPhase::DraggingOpen { .. } => {
                        self.phase = DrawerPhase::Closed;
                        Effects::one(DrawerEffect::SnappedClosed)
                    }
                    DrawerPhase::DraggingClose { .. } => {
                        self.phase = DrawerPhase::Open;
                        Effects::one(DrawerEffect::SnappedOpen)
                    }
                    DrawerPhase::Closed | DrawerPhase::Open => Effects::none(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawer_left_and_right_swipe_open_dismiss_and_veto() {
        for (edge, sign) in [(SwipeEdge::Left, 1.0f32), (SwipeEdge::Right, -1.0f32)] {
            let mut d = DrawerState::with_config(DrawerConfig {
                edge,
                width: 300.0,
                ..Default::default()
            });
            assert!(!d.is_visible());
            assert_eq!(d.visual_offset_x(300.0), -300.0 * sign);

            // Start swipe-to-open from closed.
            drop(d.step(DrawerEvent::DragStart {
                opening: true,
                now: 0.0,
            }));
            assert!(d.is_visible() && !d.is_open() && d.is_dragging());
            drop(d.step(DrawerEvent::DragMove {
                dx: 150.0 * sign,
                panel_width: 300.0,
                now: 0.1,
            }));
            assert!((d.visual_offset_x(300.0) - (-150.0 * sign)).abs() < 1e-3);
            assert!((d.scrim_opacity() - 0.5).abs() < 1e-3);

            // Overscroll past fully open rubber-bands past 0.0 without exceeding MAX_RUBBER_BAND.
            drop(d.step(DrawerEvent::DragMove {
                dx: 400.0 * sign,
                panel_width: 300.0,
                now: 0.12,
            }));
            let over = d.visual_offset_x(300.0) * sign;
            assert!(over > 0.0 && over < MAX_RUBBER_BAND);

            // Reverse flick vetoes opening even past fraction.
            let fx: Vec<_> = d
                .step(DrawerEvent::DragEnd {
                    dx: 200.0 * sign,
                    panel_width: 300.0,
                    now: 0.14,
                    velocity_x: Some(-800.0 * sign),
                })
                .into_iter()
                .collect();
            assert_eq!(fx, vec![DrawerEffect::SnappedClosed]);
            assert!(!d.is_visible());
            assert!((d.last_release_velocity() - (-800.0 * sign)).abs() < 1e-2);

            // Forward flick opens and records release velocity.
            drop(d.step(DrawerEvent::DragStart {
                opening: true,
                now: 1.0,
            }));
            let fx: Vec<_> = d
                .step(DrawerEvent::DragEnd {
                    dx: 40.0 * sign,
                    panel_width: 300.0,
                    now: 1.02,
                    velocity_x: Some(700.0 * sign),
                })
                .into_iter()
                .collect();
            assert_eq!(fx, vec![DrawerEffect::Opened]);
            assert!(d.is_open());

            // Drag to dismiss and cancel snaps open with zero release velocity.
            drop(d.step(DrawerEvent::DragStart {
                opening: false,
                now: 2.0,
            }));
            drop(d.step(DrawerEvent::DragMove {
                dx: -100.0 * sign,
                panel_width: 300.0,
                now: 2.02,
            }));
            let fx: Vec<_> = d.step(DrawerEvent::DragCancel).into_iter().collect();
            assert_eq!(fx, vec![DrawerEffect::SnappedOpen]);
            assert_eq!(d.last_release_velocity(), 0.0);

            // Drag past threshold dismisses.
            drop(d.step(DrawerEvent::DragStart {
                opening: false,
                now: 3.0,
            }));
            let fx: Vec<_> = d
                .step(DrawerEvent::DragEnd {
                    dx: -180.0 * sign,
                    panel_width: 300.0,
                    now: 3.2,
                    velocity_x: Some(0.0),
                })
                .into_iter()
                .collect();
            assert_eq!(fx, vec![DrawerEffect::Dismissed]);
            assert!(!d.is_visible());
        }
    }

    #[test]
    fn non_dismissible_drawer_refuses_drag_dismiss_and_sanitizes_nan() {
        let mut d = DrawerState::with_config(DrawerConfig {
            dismissible: false,
            ..Default::default()
        });
        drop(d.open());
        drop(d.step(DrawerEvent::DragStart {
            opening: false,
            now: 0.0,
        }));
        drop(d.step(DrawerEvent::DragMove {
            dx: f32::NAN,
            panel_width: f32::NAN,
            now: f64::NAN,
        }));
        assert_eq!(d.scrim_opacity(), 1.0);
        let fx: Vec<_> = d
            .step(DrawerEvent::DragEnd {
                dx: -250.0,
                panel_width: 300.0,
                now: 0.1,
                velocity_x: Some(-900.0),
            })
            .into_iter()
            .collect();
        assert_eq!(fx, vec![DrawerEffect::SnappedOpen]);
        assert!(d.is_open());
    }
}
