//! Pure-Rust per-target swapchain present-semaphore planning for Vulkan queue submissions.
//!
//! Kept free of `rune-vk-ffi` types so batch-ending layout checks and binary-semaphore wait/signal
//! transitions compile and unit-test on every host target without a Vulkan loader.

#![forbid(unsafe_code)]
#![cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]

/// Controls whether a submission signals each matched swapchain target's present semaphore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentSignalMode {
    /// Never signal present semaphores (e.g. direct swapchain `write_texture` or external-sync
    /// submissions). Any previously signaled, unpresented semaphore on a touched target is still
    /// waited on and cleared so `SurfaceTexture::present` transitions and re-signals it later.
    Never,
    /// Signal a target's present semaphore only when the submitted batch leaves its `(0, 0)`
    /// subresource in `PRESENT_SRC_KHR` (for example after `CommandEncoder::transition_resources`
    /// to `TextureUses::PRESENT`), avoiding a second transition-only `vkQueueSubmit` in
    /// `SurfaceTexture::present`.
    WhenReady,
    /// Always signal every target's present semaphore (`submit_for_surface` /
    /// `submit_for_surfaces`, including `SurfaceTexture::present`'s fallback transition submit).
    Always,
}

/// Summary of how a single command buffer leaves one swapchain image's `(mip 0, layer 0)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CbImageState {
    /// The command buffer neither referenced the image nor recorded raw Vulkan commands.
    Untouched,
    /// The command buffer transitioned `(0, 0)` to `PRESENT_SRC_KHR` as its final tracked state
    /// and recorded no raw Vulkan commands.
    PresentReady,
    /// The command buffer left `(0, 0)` in another layout, touched the image without a tracked
    /// `(0, 0)` transition, or recorded raw Vulkan commands (fail closed).
    Other,
}

/// Returns `true` when executing `states` in submission order leaves the swapchain image in
/// `PRESENT_SRC_KHR`.
#[must_use]
pub(crate) fn batch_ends_in_present(states: impl IntoIterator<Item = CbImageState>) -> bool {
    let mut ready = false;
    for state in states {
        match state {
            CbImageState::Untouched => {}
            CbImageState::PresentReady => ready = true,
            CbImageState::Other => ready = false,
        }
    }
    ready
}

/// Resolves whether to signal a single swapchain target's present semaphore for `mode`.
#[must_use]
#[inline]
pub(crate) const fn should_signal_present(mode: PresentSignalMode, ends_in_present: bool) -> bool {
    match mode {
        PresentSignalMode::Never => false,
        PresentSignalMode::WhenReady => ends_in_present,
        PresentSignalMode::Always => true,
    }
}

/// Binary-semaphore operations attached to one `VkSubmitInfo` for a matched swapchain target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TargetSemOps {
    /// Wait on the target's acquire semaphore (consumes it once per acquisition).
    pub(crate) wait_acquire: bool,
    /// Wait on an already-signaled, unpresented present semaphore before executing this batch (and
    /// before optionally re-signaling it) so binary-semaphore signaling never violates
    /// `VUID-VkSubmitInfo-pSignalSemaphores-00067` and follow-up non-present submits disarm it.
    pub(crate) wait_present: bool,
    /// Signal the target's present semaphore when this batch completes.
    pub(crate) signal_present: bool,
}

/// Computes the binary-semaphore wait/signal operations for one swapchain target in a submission.
#[must_use]
#[inline]
pub(crate) const fn plan_target_sem_ops(
    acquire_consumed: bool,
    present_signaled: bool,
    presented: bool,
    signal_present: bool,
) -> TargetSemOps {
    TargetSemOps {
        wait_acquire: !acquire_consumed,
        wait_present: present_signaled && !presented,
        signal_present,
    }
}

#[cfg(test)]
#[path = "present_plan_tests.rs"]
mod present_plan_tests;
