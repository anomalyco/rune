//! Launch-time display confirmation and immediate uncover recovery on macOS.
//!
//! When a macOS window draws its first frame during creation (`first_frame_after_create`),
//! AppKit may not have reported the window visible yet (`window.uncovered`). Presenting that
//! frame with `presentsWithTransaction = YES` in the order-in transaction and flushing
//! `CATransaction` immediately lets the window come on screen with its first drawable. When
//! `window.uncovered` arrives before Metal's `addPresentedHandler` callback runs, [`LaunchDisplay`]
//! stays in `AwaitingDisplay` instead of re-encoding a redundant second frame; if Metal reports
//! the pre-order-in drawable skipped (`presentedTime == 0.0`), [`LaunchDisplay`] requests one
//! immediate recovery redraw with urgent display-link admission so it never waits for the next
//! display-link tick.
//!
//! [`should_attach_launch_hook`] and [`should_detach_temporary_hook`] govern attaching a
//! lightweight `LayerHook` during launch even when no `App::on_frame_presented` hook or trace
//! is registered, so `frame.first.on_display` is always recorded and skipped pre-order-in
//! drawables are observed, then detaching the hook once the first drawable displays so steady
//! frames pay zero overhead.

use crate::machine::Effects;

/// State of a macOS window's launch-frame display confirmation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LaunchDisplay {
    /// No pre-order-in launch frame is awaiting display (either none was drawn or a drawable
    /// has already reached the display).
    #[default]
    Settled,
    /// A launch frame was presented before display confirmation and no drawable has reached the
    /// screen yet. `skipped` records whether Metal already reported a drawable skipped
    /// (`presentedTime == 0.0`), and `has_confirmation` records whether a `LayerHook` is attached
    /// to deliver `DrawableDisplayed` / `DrawableSkipped` callbacks.
    AwaitingDisplay { skipped: bool, has_confirmation: bool },
    /// One immediate recovery redraw was triggered on `window.uncovered` (or after a skipped
    /// drawable on an already-uncovered window); waits for display confirmation without firing
    /// duplicate recovery redraws.
    RedrawnAfterUncover,
}

/// Events driving [`LaunchDisplay`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDisplayEvent {
    /// The window presented its launch frame during creation while no drawable had displayed yet.
    /// `has_confirmation` is `true` when Metal's `LayerHook` is attached and can report
    /// `DrawableDisplayed` / `DrawableSkipped`; when `false`, `Uncovered` falls back to one
    /// immediate recovery redraw so an idle window can never stay blank.
    LaunchFramePresented { has_confirmation: bool },
    /// Metal reported a drawable skipped (`presentedTime == 0.0`). `uncovered` is true when
    /// AppKit already considers the window visible (`!window_occluded`).
    DrawableSkipped { uncovered: bool },
    /// Metal reported a drawable displayed (`presentedTime > 0.0`).
    DrawableDisplayed,
    /// AppKit delivered `WindowEvent::Occluded(false)` (`window.uncovered`).
    Uncovered,
    /// The window hid, closed, or replaced its surface; cancel launch recovery.
    Reset,
}

/// Actions requested by [`LaunchDisplay::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDisplayEffect {
    /// Draw immediately with urgent display-link admission (bypassing display-link `Wait`).
    RedrawNow,
}

impl LaunchDisplay {
    /// Whether this window is still waiting for its first drawable to reach the display.
    pub(crate) const fn awaiting_display(self) -> bool {
        !matches!(self, Self::Settled)
    }

    /// Whether Metal skip notifications should wake the main run loop so an already-uncovered
    /// window can redraw immediately if its launch drawable is reported skipped.
    pub(crate) const fn watches_skip(self) -> bool {
        matches!(self, Self::AwaitingDisplay { skipped: false, has_confirmation: true })
    }

    pub(crate) fn step(&mut self, event: LaunchDisplayEvent) -> Effects<LaunchDisplayEffect> {
        use LaunchDisplay as S;
        use LaunchDisplayEffect as F;
        use LaunchDisplayEvent as E;
        match (*self, event) {
            (S::Settled, E::LaunchFramePresented { has_confirmation }) => {
                *self = S::AwaitingDisplay { skipped: false, has_confirmation };
                Effects::none()
            }
            (S::AwaitingDisplay { .. } | S::RedrawnAfterUncover, E::DrawableDisplayed | E::Reset) => {
                *self = S::Settled;
                Effects::none()
            }
            (S::AwaitingDisplay { skipped: true, .. }, E::Uncovered)
            | (S::AwaitingDisplay { has_confirmation: false, .. }, E::Uncovered) => {
                *self = S::RedrawnAfterUncover;
                Effects::one(F::RedrawNow)
            }
            (S::AwaitingDisplay { .. }, E::DrawableSkipped { uncovered: true }) => {
                *self = S::RedrawnAfterUncover;
                Effects::one(F::RedrawNow)
            }
            (S::AwaitingDisplay { skipped: false, has_confirmation }, E::DrawableSkipped { uncovered: false }) => {
                *self = S::AwaitingDisplay { skipped: true, has_confirmation };
                Effects::none()
            }
            _ => Effects::none(),
        }
    }
}

/// Whether a newly created macOS GPU window should attach a lightweight untraced `LayerHook`
/// when no persistent hook (`--trace`, `App::on_frame_presented`, or transparent `Shadow`) is
/// already active, so `frame.first.on_display` is recorded and pre-order-in skipped drawables
/// are observed.
pub(crate) const fn should_attach_launch_hook(
    has_persistent_log: bool,
    visible: bool,
    is_panel: bool,
    on_display_recorded: bool,
) -> bool {
    if has_persistent_log {
        return false;
    }
    (visible && !is_panel) || !on_display_recorded
}

/// Whether a temporary (non-persistent) macOS `LayerHook` can be detached once the window's
/// first drawable has displayed (`displayed`) and no one-shot `Tx::after_presented` callback is
/// waiting on a Metal drawable.
pub(crate) const fn should_detach_temporary_hook(
    has_persistent_log: bool,
    has_shadow: bool,
    has_pending_after_presented: bool,
    launch_display: LaunchDisplay,
    displayed: bool,
) -> bool {
    !has_persistent_log
        && !has_shadow
        && !has_pending_after_presented
        && !launch_display.awaiting_display()
        && displayed
}

#[cfg(target_os = "macos")]
impl super::Win {
    /// Presents a newly created window's first frame inside the order-in Core Animation
    /// transaction (`presentsWithTransaction = YES`), restoring async presentation right after.
    pub(in crate::window) fn set_launch_transaction(&mut self, on: bool) {
        if let Some(surface) = &self.surface {
            self.native.materials.set_launch(surface, on);
        }
    }

    /// Arms launch-display confirmation after the first GPU frame presents during window creation.
    pub(in crate::window) fn arm_launch_display(&mut self) {
        if self.surface.is_none()
            || self.native.present_log.as_ref().is_some_and(|log| log.on_screen() > 0)
        {
            return;
        }
        let has_confirmation = self.native.present.is_some() && self.native.present_log.is_some();
        let _ = self
            .native
            .launch_display
            .step(LaunchDisplayEvent::LaunchFramePresented { has_confirmation });
        if let Some(log) = &self.native.present_log {
            log.watch_skip(self.native.launch_display.watches_skip());
        }
    }

    /// Resets launch-display tracking and clears its skip wake flag (on hide, close, or surface
    /// replacement).
    pub(in crate::window) fn reset_launch_display(&mut self) {
        let _ = self.native.launch_display.step(LaunchDisplayEvent::Reset);
        if let Some(log) = &self.native.present_log {
            log.watch_skip(false);
        }
    }

    /// Ensures a macOS Metal `LayerHook` and active callback buffer exist before acquiring a
    /// drawable with queued `Tx::after_presented` callbacks.
    pub(in crate::window) fn ensure_after_presented_hook(&mut self) {
        if self.native.present.is_none()
            && let Some(surface) = self.surface.as_ref()
        {
            let log = self
                .native
                .present_log
                .clone()
                .unwrap_or_else(|| std::sync::Arc::new(crate::frame::present_time::metal::Log::untraced()));
            if let Some(hook) = crate::frame::present_time::metal::LayerHook::attach(surface, log.clone()) {
                self.native.present = Some(hook);
                self.native.present_log = Some(log);
            }
        }
        if self.native.present.is_some()
            && let Some(log) = self.native.present_log.as_ref()
        {
            log.set_after_presented_active(true);
        }
    }
}

#[cfg(test)]
#[path = "launch_display_tests.rs"]
mod tests;
