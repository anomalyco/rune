//! Explicit dynamic `CAMetalLayer` drawable-count policy for macOS windows.
//!
//! Keeps a window at 2 drawables (`desired_maximum_frame_latency = 1`, saving one full-screen
//! IOSurface) across launch, Frame 1, idle rest, isolated 1-frame wakes (caret blinks, single
//! hovers/keystrokes), and reading. Promotes to 3 drawables (`desired_maximum_frame_latency = 2`)
//! when continuous multi-frame motion (`>= 2` consecutive active frames) or an active
//! wheel/trackpad gesture begins so 60 Hz and 120 Hz ProMotion scrolling never stall on
//! `nextDrawable()`. Demotes back to 2 drawables on idle rest (`RestEffect::GiveBackUnused` /
//! `GiveBackAll`) once GPU work has drained (`0` frames in flight), evicting idle back-buffer
//! `IOSurface`s on macOS by transiently cycling `drawableSize` through `1×1` and restoring it
//! inside an action-disabled `CATransaction` without touching `layer.contents` or redrawing;
//! on wake, `MetalSurface` holds a second acquire until the first post-eviction frame presents.

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

/// Maximum window after an idle `Three -> Two` `CAMetalLayer.setMaximumDrawableCount(2)`
/// demotion during which CoreAnimation's single self-triggered unsolicited `RedrawRequested`
/// may be skipped without risking swallowing a later genuine OS expose.
#[doc(hidden)] pub const DEMOTE_EXPOSE_WINDOW: Duration = Duration::from_millis(100);

/// Explicit 1-shot, time-bounded state machine for the single unsolicited macOS `RedrawRequested`
/// emitted by CoreAnimation immediately after `CAMetalLayer.setMaximumDrawableCount(2)` at rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum DemoteExpose {
    #[default]
    Idle,
    Expecting { until: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DemoteExposeEvent {
    Armed { now: Instant },
    UnsolicitedPaint { now: Instant },
    Invalidate,
}

impl DemoteExpose {
    /// Pure transition returning `true` only when `event` consumes a live, unexpired 1-shot
    /// post-demotion expose window.
    #[doc(hidden)] pub fn step(&mut self, event: DemoteExposeEvent) -> bool {
        match (*self, event) {
            (_, DemoteExposeEvent::Armed { now }) => {
                *self = Self::Expecting { until: now + DEMOTE_EXPOSE_WINDOW };
                false
            }
            (Self::Expecting { until }, DemoteExposeEvent::UnsolicitedPaint { now }) => {
                *self = Self::Idle;
                now <= until
            }
            (Self::Idle, DemoteExposeEvent::UnsolicitedPaint { .. })
            | (_, DemoteExposeEvent::Invalidate) => {
                *self = Self::Idle;
                false
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn arm(&mut self, now: Instant) {
        let _ = self.step(DemoteExposeEvent::Armed { now });
    }

    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        let _ = self.step(DemoteExposeEvent::Invalidate);
    }

    #[inline]
    #[doc(hidden)] pub fn consume_if_within(&mut self, now: Instant) -> bool {
        self.step(DemoteExposeEvent::UnsolicitedPaint { now })
    }
}

/// Explicit state machine governing a macOS window surface's active `CAMetalLayer` drawable count.
///
/// Windows whose caller explicitly opted into double-buffering (`.frame_latency(1)`, so
/// `desired_maximum_frame_latency == 1`, e.g. auxiliary windows) stay in [`Self::FixedTwo`]
/// permanently and never promote. Automatic macOS main windows start in [`Self::Two`] (2
/// drawables), warm through [`Self::TwoWarm`] on a single active frame, promote to [`Self::Three`]
/// (3 drawables) on consecutive active frames or active scroll gestures, and demote back to
/// [`Self::Two`] on idle rest once GPU work drains (waiting in [`Self::Demoting`] when GPU work
/// is still in flight).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DrawableCountPolicy {
    /// Explicitly capped at 2 drawables (`max_in_flight = 1`); never promotes.
    FixedTwo,
    /// Dynamic policy currently at 2 drawables (`max_in_flight = 1`), settled / idle.
    Two,
    /// Dynamic policy at 2 drawables after 1 consecutive active frame; a second consecutive active
    /// frame promotes to [`Self::Three`], whereas settling idle returns to [`Self::Two`] without
    /// allocating a 3rd drawable.
    TwoWarm,
    /// Dynamic policy currently at 3 drawables (`max_in_flight = 2`) for continuous motion or
    /// scrolling at full 60 Hz / 120 Hz ProMotion throughput.
    Three,
    /// Dynamic policy currently at 3 drawables (`max_in_flight = 2`) whose idle rest arrived while
    /// GPU work was still in flight; demotes to [`Self::Two`] as soon as GPU completion drains, or
    /// returns to [`Self::Three`] if another frame draws first.
    Demoting,
}

/// Compatibility alias for `Win::native.launch_drawables` and window-creation call sites.
#[doc(hidden)] pub type LaunchDrawables = DrawableCountPolicy;

/// Pure transition inputs for [`DrawableCountPolicy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DrawableCountEvent {
    /// A visible frame settled on screen.
    ///
    /// - `active`: true when another frame is immediately queued (`!idle` or trace active).
    /// - `gesture_active`: true when a continuous trackpad/wheel gesture is currently active
    ///   (promotes immediately from [`DrawableCountPolicy::Two`] so the next gesture frame has 3
    ///   drawables).
    FrameSettled { active: bool, gesture_active: bool },
    /// An unchanged quiet frame settled the window to idle without presenting a new drawable.
    SettledIdle,
    /// Idle rest (`RestEffect::GiveBackUnused`) or unseen rest (`RestEffect::GiveBackAll`) fired.
    ///
    /// - `gpu_drained`: true when non-blocking `Device::poll(Poll)` confirmed 0 frames in flight.
    /// - `can_demote`: true when the active backend supports fast-path latency lowering without a
    ///   full `Surface::configure` (Rune native Metal).
    IdleRest { gpu_drained: bool, can_demote: bool },
    /// Deferred non-blocking GPU retirement completed while the window is still resting.
    GpuDrained { can_demote: bool },
    /// Fast-path demotion (`2 -> 1`) was declined because a presented frame on this surface was
    /// still in flight; wait in [`DrawableCountPolicy::Demoting`] for [`Self::GpuDrained`].
    DemoteDeferred,
    /// Steady display or caller target latency ceiling changed (`1..=2`), while `current` is the
    /// surface configuration's current `desired_maximum_frame_latency`.
    DisplayTarget { target: u32, current: u32 },
}

/// Pure transition output for [`DrawableCountPolicy::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DrawableCountEffect {
    /// Update the surface's active frame latency (`1` = 2 drawables, `2` = 3 drawables).
    SetLatency(u32),
}

impl DrawableCountPolicy {
    /// Steady-state default for surfaces initialized outside the launch-cap path (e.g. CPU-first
    /// handover or GPU-loss surface recreation configured directly at `FRAME_LATENCY`).
    #[allow(non_upper_case_globals)]
    #[doc(hidden)] pub const Steady: Self = Self::Three;

    /// Caps a new surface's `config` at 2 drawables (`desired_maximum_frame_latency = 1`).
    ///
    /// Explicit `.frame_latency(1)` windows enter [`Self::FixedTwo`] and never promote; automatic
    /// windows (`desired_maximum_frame_latency >= 2`) start in [`Self::Two`] and promote to 3
    /// drawables only when continuous motion or a scroll gesture begins.
    #[doc(hidden)] pub fn cap(config: &mut rune_gpu::SurfaceConfiguration) -> Self {
        if config.desired_maximum_frame_latency <= 1 {
            return Self::FixedTwo;
        }
        config.desired_maximum_frame_latency = 1;
        Self::Two
    }

    /// Whether idle rest should poll for GPU drain and attempt a `Three -> Two` demotion.
    #[doc(hidden)] pub const fn wants_idle_demote(self) -> bool {
        matches!(self, Self::Three | Self::Demoting)
    }

    /// Expected `desired_maximum_frame_latency` (`1` for 2 drawables, `2` for 3 drawables) for
    /// this state.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn desired_latency(self) -> u32 {
        match self {
            Self::FixedTwo | Self::Two | Self::TwoWarm => 1,
            Self::Three | Self::Demoting => 2,
        }
    }

    /// Pure state transition for [`DrawableCountPolicy`].
    #[doc(hidden)] pub fn step(&mut self, event: DrawableCountEvent) -> Effects<DrawableCountEffect> {
        use DrawableCountEffect as F;
        use DrawableCountEvent as E;
        use DrawableCountPolicy as S;

        match (*self, event) {
            (S::FixedTwo, E::FrameSettled { .. } | E::SettledIdle | E::IdleRest { .. } | E::GpuDrained { .. } | E::DemoteDeferred) => {
                Effects::none()
            }
            (S::Two, E::FrameSettled { gesture_active: true, .. }) => {
                *self = S::Three;
                Effects::one(F::SetLatency(2))
            }
            (S::Two, E::FrameSettled { active: true, gesture_active: false }) => {
                *self = S::TwoWarm;
                Effects::none()
            }
            (S::Two, E::FrameSettled { active: false, gesture_active: false }) => Effects::none(),
            (S::TwoWarm, E::FrameSettled { active: true, .. } | E::FrameSettled { gesture_active: true, .. }) => {
                *self = S::Three;
                Effects::one(F::SetLatency(2))
            }
            (S::TwoWarm, E::FrameSettled { active: false, gesture_active: false }) => {
                *self = S::Two;
                Effects::none()
            }
            (S::Three, E::FrameSettled { .. }) => Effects::none(),
            (S::Demoting, E::FrameSettled { .. }) => {
                *self = S::Three;
                Effects::none()
            }

            (S::TwoWarm, E::SettledIdle) => {
                *self = S::Two;
                Effects::none()
            }
            (S::Two | S::Three | S::Demoting, E::SettledIdle) => Effects::none(),

            (S::Two, E::IdleRest { .. }) => Effects::none(),
            (S::TwoWarm, E::IdleRest { .. }) => {
                *self = S::Two;
                Effects::none()
            }
            (S::Three | S::Demoting, E::IdleRest { can_demote: false, .. }) => {
                *self = S::Three;
                Effects::none()
            }
            (S::Three | S::Demoting, E::IdleRest { gpu_drained: true, can_demote: true }) => {
                *self = S::Two;
                Effects::one(F::SetLatency(1))
            }
            (S::Three | S::Demoting, E::IdleRest { gpu_drained: false, can_demote: true }) => {
                *self = S::Demoting;
                Effects::none()
            }

            (S::Demoting, E::GpuDrained { can_demote: true }) => {
                *self = S::Two;
                Effects::one(F::SetLatency(1))
            }
            (S::Demoting, E::GpuDrained { can_demote: false }) => {
                *self = S::Three;
                Effects::none()
            }
            (S::Two | S::TwoWarm | S::Three, E::GpuDrained { .. }) => Effects::none(),

            (S::Two, E::DemoteDeferred) => {
                *self = S::Demoting;
                Effects::none()
            }
            (S::TwoWarm | S::Three | S::Demoting, E::DemoteDeferred) => Effects::none(),

            (state, E::DisplayTarget { target, current }) => {
                let target = target.clamp(1, 2);
                if target <= 1 {
                    *self = S::FixedTwo;
                    if current != 1 {
                        Effects::one(F::SetLatency(1))
                    } else {
                        Effects::none()
                    }
                } else {
                    if state == S::FixedTwo {
                        *self = if current >= 2 { S::Three } else { S::Two };
                    }
                    Effects::none()
                }
            }
        }
    }

    /// Thin delegate to [`Self::step`] for [`DrawableCountEvent::FrameSettled`].
    #[doc(hidden)] pub fn settle_frame(&mut self, active: bool, gesture_active: bool) -> Option<u32> {
        self.step(DrawableCountEvent::FrameSettled {
            active,
            gesture_active,
        })
        .into_iter()
        .next()
        .map(|DrawableCountEffect::SetLatency(latency)| latency)
    }

    /// Thin delegate to [`Self::step`] for [`DrawableCountEvent::IdleRest`].
    #[doc(hidden)] pub fn idle_rest(&mut self, gpu_drained: bool, can_demote: bool) -> Option<u32> {
        self.step(DrawableCountEvent::IdleRest {
            gpu_drained,
            can_demote,
        })
        .into_iter()
        .next()
        .map(|DrawableCountEffect::SetLatency(latency)| latency)
    }

    /// Reconciles the target steady latency ceiling after a display change.
    #[doc(hidden)] pub fn sync_target(&mut self, target: u32, current: u32) -> Option<u32> {
        self.step(DrawableCountEvent::DisplayTarget { target, current })
            .into_iter()
            .next()
            .map(|DrawableCountEffect::SetLatency(latency)| latency)
    }
}
