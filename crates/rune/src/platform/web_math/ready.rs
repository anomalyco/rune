//! Pure-Rust first-readiness state machine for web apps and islands (`#7928`).
//!
//! Mirrors native [`crate::window::state::first_frame::FirstFrame`]'s `OnReady` lifecycle:
//! - A visible canvas waits for Frame 0 to present (`Drawn`), bounded by [`READY_FALLBACK`] (1 s)
//!   so suppressed browser `requestAnimationFrame` callbacks (such as a hidden tab or deferred
//!   `IntersectionObserver` delivery) never starve `App::on_ready` / `WebIsland::on_ready`.
//! - A canvas that mounts covered (hidden tab, `display: none` / `0x0` suspended, or offscreen
//!   `Occluded(true)`) or whose first redraw skips for coverage (`SkippedCovered`) runs `on_ready`
//!   without configuring a WebGPU swapchain, allocating a CPU backing store, or marking
//!   `web.first.presented`.
//! - Closing, quitting, or unmounting before `on_ready` runs disarms the machine (`Disarm`) so
//!   `on_ready` never runs for a retired canvas.
//!
//! Kept in `platform::web_math` so every transition and deadline rule compiles and tests natively
//! off `wasm32`.
#![cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

/// Maximum time a newly mounted web canvas waits for its first presented frame before running
/// `on_ready` anyway (matching native `window::surface::win::READY_FALLBACK`).
pub(crate) const READY_FALLBACK: Duration = Duration::from_secs(1);

/// Tracks whether a mounted web app or island still owes its one-shot `on_ready` callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebFirstReady {
    /// Waiting to run `on_ready` on Frame 0 presentation, on a covered skip, or once `fallback`
    /// arrives.
    Waiting { fallback: Option<Instant> },
    /// `on_ready` has fired or been permanently disarmed by close, quit, or unmount.
    Ran,
}

impl Default for WebFirstReady {
    fn default() -> Self {
        Self::Waiting { fallback: None }
    }
}

/// Inputs driving [`WebFirstReady::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebFirstReadyEvent {
    /// The web app or island finished startup at `now`. When `covered` is true (hidden tab,
    /// `0x0` / `display: none` suspended, or already `Occluded(true)`), `on_ready` fires at once
    /// without waiting for a drawn frame.
    Opened { now: Instant, covered: bool },
    /// Frame 0 drew and presented on screen.
    Drawn,
    /// A frame attempt skipped or missed for coverage before Frame 0 presented.
    SkippedCovered,
    /// Event loop woke at `now` (`about_to_wait` or `ResumeTimeReached`).
    Tick { now: Instant },
    /// The app or island closed, quit, or unmounted before `on_ready` ran.
    Disarm,
}

/// Side effects emitted by [`WebFirstReady::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebFirstReadyEffect {
    /// Run `on_ready` once (and, if still unpolled while covered, run an initial covered poll).
    RunOnReady,
}

impl WebFirstReady {
    /// Advances the readiness state machine for `event`.
    pub(crate) fn step(&mut self, event: WebFirstReadyEvent) -> Effects<WebFirstReadyEffect> {
        match (*self, event) {
            (Self::Waiting { .. }, WebFirstReadyEvent::Opened { now, covered: false }) => {
                *self = Self::Waiting {
                    fallback: Some(now + READY_FALLBACK),
                };
                Effects::none()
            }
            (Self::Waiting { .. }, WebFirstReadyEvent::Opened { covered: true, .. }) => {
                *self = Self::Ran;
                Effects::one(WebFirstReadyEffect::RunOnReady)
            }
            (
                Self::Waiting { .. },
                WebFirstReadyEvent::Drawn | WebFirstReadyEvent::SkippedCovered,
            ) => {
                *self = Self::Ran;
                Effects::one(WebFirstReadyEffect::RunOnReady)
            }
            (Self::Waiting { fallback: Some(at) }, WebFirstReadyEvent::Tick { now })
                if now >= at =>
            {
                *self = Self::Ran;
                Effects::one(WebFirstReadyEffect::RunOnReady)
            }
            (Self::Waiting { .. }, WebFirstReadyEvent::Tick { .. }) => Effects::none(),
            (Self::Waiting { .. }, WebFirstReadyEvent::Disarm) => {
                *self = Self::Ran;
                Effects::none()
            }
            (Self::Ran, _) => Effects::none(),
        }
    }

    /// Pending fallback wake deadline while waiting for Frame 0, or `None` once fired/disarmed.
    #[inline]
    pub(crate) const fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Waiting { fallback } => *fallback,
            Self::Ran => None,
        }
    }

    /// Whether the fallback deadline has arrived at `now`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn is_due(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|at| now >= at)
    }

    /// Whether `on_ready` is still waiting to fire or be disarmed.
    #[cfg(test)]
    #[inline]
    pub(crate) const fn is_waiting(&self) -> bool {
        matches!(self, Self::Waiting { .. })
    }
}

/// Clears a suppressed armed `rAF` when [`WebFirstReady`] fires its `READY_FALLBACK` timer so
/// `plan_canvas_wake_with_cap` never stays in `WebRafPhase::Armed -> WaitOnly` and starves
/// `ControlFlow::WaitUntil` timers scheduled by the initial covered `AppSpec::poll`.
///
/// Transitions `WebRafPhase::Armed` into `WebRafPhase::Occluded { dirty: true }` (and marks any
/// already-`Occluded` phase dirty) so covered timers keep advancing via `covered_wake` while rAF
/// stays suppressed, while the first delivered `RedrawRequested` or `Occluded(false)` restores
/// normal visible drawing.
#[inline]
pub(crate) fn on_first_ready_fallback_raf(raf: &mut super::raf_wake::WebRafState) {
    use super::raf_wake::{WebRafEvent, step_web_raf};
    if raf.is_armed() {
        let _ = step_web_raf(raf, WebRafEvent::Occluded(true));
    }
    let _ = step_web_raf(raf, WebRafEvent::CoveredDirty);
}

#[cfg(test)]
#[path = "ready_tests.rs"]
mod tests;
