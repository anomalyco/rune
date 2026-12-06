//! Repeated device-loss accounting, fallback mode, and owed Wayland recovery presents for one window.

use std::time::Duration;

use crate::time::Instant;

/// What a frame does about a surface that can't draw (`Host::replace_lost_surface`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum SurfaceStep {
    /// Try a replacement in `mode`. `switched_to_software` is true on the single transition
    /// from hardware to software so the caller logs it once.
    Replace {
        mode: crate::gpu::fallback::GpuMode,
        switched_to_software: bool,
    },
    /// The active fallback chain is exhausted (or pinned/unavailable): give the window up.
    GiveUp,
}

/// Repeated device-loss accounting and fallback mode for one window (`Host::replace_lost_surface`),
/// backed directly by `rune_gpu::fallback::LossState`: 3 losses per mode with 1 forgiven per
/// 5 minutes, hardware -> software -> give up (unless pinned or no software adapter exists).
/// A single healthy frame does not reset the count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) struct SurfaceRetries {
    state: crate::gpu::fallback::LossState,
    /// A lost present or replacement device still owes a healthy frame even if a Wayland
    /// `wl_surface.frame` callback armed by `pre_present_notify` never completes.
    needs_present: bool,
}

/// Losses in one mode within the forgiveness window before falling back or giving up.
pub(in crate::window) const SURFACE_TRIES: u8 = crate::gpu::fallback::LOSS_LIMIT;
/// The first wait between replacements; each one after waits a further `SURFACE_BACKOFF`.
pub(in crate::window) const SURFACE_BACKOFF: Duration = Duration::from_millis(100);

impl SurfaceRetries {
    /// Starts with zero recorded losses in `mode`.
    pub(in crate::window) const fn for_mode(mode: crate::gpu::fallback::GpuMode) -> Self {
        Self { state: crate::gpu::fallback::LossState::for_mode(mode), needs_present: false }
    }

    /// Whether a Wayland recovery paint is due: the device is lost or a lost present /
    /// replacement device has not yet presented a healthy frame, and no backoff is pending.
    pub(in crate::window) const fn recovery_paint_due(&self, lost: bool, waiting: bool) -> bool {
        (self.needs_present || lost) && !waiting
    }

    /// Marks that a healthy present is owed before Wayland recovery pacing returns to normal.
    pub(in crate::window) fn note_lost(&mut self) {
        self.needs_present = true;
    }

    /// Clears any owed recovery present after a frame finishes presentation on a live device.
    pub(in crate::window) fn note_presented(&mut self) {
        self.needs_present = false;
    }

    /// Records a loss at `now` and returns whether to replace (and in which mode) or give up.
    pub(in crate::window) fn attempt(
        &mut self,
        now: Instant,
        policy: crate::gpu::fallback::Policy,
        software_available: bool,
    ) -> SurfaceStep {
        self.note_lost();
        let effect = crate::gpu::fallback::step_loss(
            &mut self.state,
            crate::gpu::fallback::LossEvent::Replace { now, policy, software_available },
        )
        .into_iter()
        .next();
        match effect {
            Some(crate::gpu::fallback::LossEffect::Replace { mode, switched_to_software }) => {
                SurfaceStep::Replace { mode, switched_to_software }
            }
            Some(crate::gpu::fallback::LossEffect::GiveUp) | None => SurfaceStep::GiveUp,
        }
    }

    /// When to try again after a replacement that failed at `now`, or None if the next loss
    /// would exhaust the fallback chain.
    pub(in crate::window) fn retry(
        &self,
        now: Instant,
        policy: crate::gpu::fallback::Policy,
        software_available: bool,
    ) -> Option<Instant> {
        self.state.next_backoff(now, policy, software_available, SURFACE_BACKOFF)
    }

    /// When to retry after a frame whose device was lost during submission or presentation, or
    /// None if the next loss at `now` exhausts the fallback chain.
    pub(in crate::window) fn loss_retry(
        &self,
        now: Instant,
        policy: crate::gpu::fallback::Policy,
        software_available: bool,
    ) -> Option<Instant> {
        self.state.next_backoff(now, policy, software_available, SURFACE_BACKOFF)
    }

    /// Records that a replacement attempt failed at `now` (counts a failed hardware->software
    /// switch as software loss 1).
    pub(in crate::window) fn note_replace_failed(&mut self, now: Instant) {
        let effects = crate::gpu::fallback::step_loss(
            &mut self.state,
            crate::gpu::fallback::LossEvent::ReplaceFailed { now },
        );
        debug_assert!(effects.is_empty());
    }

    /// Records that the window is now running on a software adapter (`DeviceType::Cpu`).
    pub(in crate::window) fn note_software(&mut self) {
        let effects = crate::gpu::fallback::step_loss(
            &mut self.state,
            crate::gpu::fallback::LossEvent::OnSoftware,
        );
        debug_assert!(effects.is_empty());
    }

    /// Records that software fallback found no usable software adapter on this host.
    pub(in crate::window) fn note_no_software(&mut self) {
        let effects = crate::gpu::fallback::step_loss(
            &mut self.state,
            crate::gpu::fallback::LossEvent::NoSoftwareAdapter,
        );
        debug_assert!(effects.is_empty());
    }

    #[cfg(test)]
    pub(in crate::window) fn failures(&self, now: Instant) -> u8 {
        self.state.effective_losses(now)
    }

    #[cfg(test)]
    pub(in crate::window) fn mode(&self) -> Option<crate::gpu::fallback::GpuMode> {
        self.state.mode()
    }
}
