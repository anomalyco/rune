//! Hardware-only adapter-probe classification for background GPU warm-up (`render::warm`).
//!
//! Keeps speculative idle warm-up from calling `adapter.request_device`, compiling shaders, or
//! submitting an offscreen clear pass when only software adapters qualify, while preserving
//! clean-slot semantics for other windows and later explicit software requests.

use crate::render::device::DisplayDeviceError;

/// Whether `make_owned` should enforce a hardware-only adapter probe before `request_device`.
///
/// True for Linux idle handover (`requested_hardware_only`) and for Linux pre-display warm-up
/// before `EventLoop::run_app` registers a windowing display handle (`linux_pre_display_gl_deferred`),
/// so `lavapipe` is rejected before `request_device` instead of creating and dropping a device.
#[doc(hidden)] pub const fn effective_hardware_only(
    requested_hardware_only: bool,
    linux_pre_display_gl_deferred: bool,
) -> bool {
    requested_hardware_only || linux_pre_display_gl_deferred
}

/// Classification of [`crate::render::Gpu::try_for_display_with_requirement`] for `render::warm`.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DisplayDeviceDecision<G> {
    /// A qualifying GPU device was created.
    Ready(G),
    /// Caller explicitly requested `hardware_only` and only software adapters qualified (rejected
    /// before `request_device`, shader compilation, and the 8x8 clear pass).
    NoHardwareAdapter,
    /// Linux pre-display warm-up deferred software/missing Vulkan until `EventLoop::run_app`
    /// registers the display handle (does not latch a `Terminal` owner).
    DeferredPreDisplay,
    /// No qualifying GPU adapter was available (missing drivers or zero matching adapters).
    NoAdapter(String),
    /// Genuine initialization failure.
    Failed(String),
}

/// Maps the typed display-device result into a warm-up build decision.
#[doc(hidden)] pub fn classify_display_device<G>(
    result: Result<G, DisplayDeviceError>,
    requested_hardware_only: bool,
    linux_pre_display_gl_deferred: bool,
) -> DisplayDeviceDecision<G> {
    match result {
        Ok(gpu) => DisplayDeviceDecision::Ready(gpu),
        Err(DisplayDeviceError::NoHardwareAdapter(_)) => {
            if requested_hardware_only {
                DisplayDeviceDecision::NoHardwareAdapter
            } else {
                DisplayDeviceDecision::DeferredPreDisplay
            }
        }
        Err(DisplayDeviceError::NoAdapter(err)) => {
            if linux_pre_display_gl_deferred {
                DisplayDeviceDecision::DeferredPreDisplay
            } else {
                DisplayDeviceDecision::NoAdapter(err)
            }
        }
        Err(DisplayDeviceError::Failed(err)) => {
            if linux_pre_display_gl_deferred {
                DisplayDeviceDecision::DeferredPreDisplay
            } else {
                DisplayDeviceDecision::Failed(err)
            }
        }
    }
}
